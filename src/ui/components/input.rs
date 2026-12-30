use super::caret::CaretMotion;
use super::text_selection::{composition_selection, utf8_offset_for_utf16 as offset_from_utf16};
use crate::ui::state::theme::ThemeState;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font,
    GlobalElementId, Hsla, InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement, Pixels,
    Point, Render, RenderOnce, ShapedLine, SharedString, StatefulInteractiveElement, Style, Styled, TextRun, UnderlineStyle,
    Utf16Selection, Window, actions, div, fill, hsla, point, px, relative, size,
};
use std::ops::Range;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

const CURSOR_BLINK_HALF_PERIOD: Duration = Duration::from_millis(500);
const INPUT_UNDO_LIMIT: usize = 128;
const INPUT_UNDO_COALESCE_WINDOW: Duration = Duration::from_millis(650);
const CARET_WIDTH: f32 = 1.5;

actions!(
    input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        SelectHome,
        SelectEnd,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        BackspaceWord,
        DeleteWord,
        Paste,
        Cut,
        Copy,
        Undo,
        Redo,
        Enter,
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("Input")),
        KeyBinding::new("delete", Delete, Some("Input")),
        KeyBinding::new("left", Left, Some("Input")),
        KeyBinding::new("right", Right, Some("Input")),
        KeyBinding::new("shift-left", SelectLeft, Some("Input")),
        KeyBinding::new("shift-right", SelectRight, Some("Input")),
        KeyBinding::new("shift-home", SelectHome, Some("Input")),
        KeyBinding::new("shift-end", SelectEnd, Some("Input")),
        KeyBinding::new("ctrl-left", WordLeft, Some("Input")),
        KeyBinding::new("ctrl-right", WordRight, Some("Input")),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, Some("Input")),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, Some("Input")),
        KeyBinding::new("home", Home, Some("Input")),
        KeyBinding::new("end", End, Some("Input")),
        KeyBinding::new("ctrl-backspace", BackspaceWord, Some("Input")),
        KeyBinding::new("ctrl-delete", DeleteWord, Some("Input")),
        KeyBinding::new("enter", Enter, Some("Input")),
        KeyBinding::new("ctrl-a", SelectAll, Some("Input")),
        KeyBinding::new("ctrl-v", Paste, Some("Input")),
        KeyBinding::new("ctrl-c", Copy, Some("Input")),
        KeyBinding::new("ctrl-x", Cut, Some("Input")),
        KeyBinding::new("ctrl-z", Undo, Some("Input")),
        KeyBinding::new("ctrl-y", Redo, Some("Input")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("Input")),
    ]);
}

#[derive(Clone)]
pub enum InputEvent {
    Change,
    PressEnter { secondary: bool },
    Focus,
    Blur,
}

#[derive(Clone, Copy, Default)]
pub enum InputSize {
    Small,
    #[default]
    Medium,
}

#[derive(Clone, Copy)]
struct InputMetrics {
    height: f32,
    radius: f32,
    gap: f32,
    padding_x: f32,
    clear_slot: f32,
    clear_icon: f32,
    text_size: f32,
}

#[derive(Clone)]
struct InputEditSnapshot {
    value: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

/// Cached, display-only projection for a long unfocused field. The editable
/// value and full shaped line remain authoritative for keyboard/IME/copy.
#[derive(Clone)]
struct IdleProjection {
    width: Pixels,
    prefix_len: usize,
    line: ShapedLine,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InputEditKind {
    Insert,
    Delete,
    Replace,
}

impl InputSize {
    fn metrics(self) -> InputMetrics {
        match self {
            Self::Small => InputMetrics {
                height: 28.0,
                radius: 9.0,
                gap: 2.0,
                padding_x: 11.0,
                clear_slot: 24.0,
                clear_icon: 14.0,
                text_size: 13.0,
            },
            Self::Medium => InputMetrics {
                height: 38.0,
                radius: 10.0,
                gap: 3.0,
                padding_x: 11.0,
                clear_slot: 28.0,
                clear_icon: 16.0,
                text_size: 14.0,
            },
        }
    }
}

pub struct InputState {
    focus_handle: FocusHandle,
    neutral_focus_frame: bool,
    value: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_layout_display_text: SharedString,
    last_layout_marked_range: Option<Range<usize>>,
    last_layout_font_size: Option<Pixels>,
    last_layout_font: Option<Font>,
    last_layout_color: Option<Hsla>,
    last_layout_placeholder_active: bool,
    last_bounds: Option<Bounds<Pixels>>,
    horizontal_offset: Pixels,
    idle_projection: Option<IdleProjection>,
    is_selecting: bool,
    caret_motion: CaretMotion,
    cursor_blink_generation: u64,
    cursor_blink_started: Instant,
    cursor_blink_fallback: Option<gpui::Task<()>>,
    _focus_subscriptions: [gpui::Subscription; 2],
    undo_stack: Vec<InputEditSnapshot>,
    redo_stack: Vec<InputEditSnapshot>,
    last_edit_checkpoint_at: Option<Instant>,
    last_edit_kind: Option<InputEditKind>,
}

impl EventEmitter<InputEvent> for InputState {}

impl InputState {
    #[cfg(test)]
    pub(crate) fn text_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_bounds
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let focus_subscription = cx.on_focus(&focus_handle, window, |this, _, cx| {
            this.reset_cursor_blink();
            cx.emit(InputEvent::Focus);
            cx.notify();
        });
        let blur_subscription = cx.on_blur(&focus_handle, window, |this, _, cx| {
            this.is_selecting = false;
            this.caret_motion.reset();
            this.reset_cursor_blink();
            cx.emit(InputEvent::Blur);
            cx.notify();
        });

        Self {
            focus_handle,
            neutral_focus_frame: false,
            value: SharedString::from(""),
            placeholder: SharedString::from(""),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_layout_display_text: SharedString::from(""),
            last_layout_marked_range: None,
            last_layout_font_size: None,
            last_layout_font: None,
            last_layout_color: None,
            last_layout_placeholder_active: false,
            last_bounds: None,
            horizontal_offset: px(0.),
            idle_projection: None,
            is_selecting: false,
            caret_motion: CaretMotion::default(),
            cursor_blink_generation: 0,
            cursor_blink_started: Instant::now(),
            cursor_blink_fallback: None,
            _focus_subscriptions: [focus_subscription, blur_subscription],
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_edit_checkpoint_at: None,
            last_edit_kind: None,
        }
    }

    pub fn value(&self) -> SharedString {
        self.value.clone()
    }
    /// Completion widgets must leave IME composition keys to the input method.
    pub(crate) fn is_composing(&self) -> bool {
        self.marked_range.is_some()
    }

    pub fn set_value(
        &mut self,
        value: impl Into<SharedString>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.into();
        let end = value.len();
        if self.value == value
            && self.selected_range == (end..end)
            && !self.selection_reversed
            && self.marked_range.is_none()
        {
            return;
        }
        self.clear_edit_history();
        self.value = value;
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    pub fn set_text(&mut self, value: impl Into<SharedString>, cx: &mut Context<Self>) {
        let value = value.into();
        let end = value.len();
        if self.value == value
            && self.selected_range == (end..end)
            && !self.selection_reversed
            && self.marked_range.is_none()
        {
            return;
        }
        self.clear_edit_history();
        self.value = value;
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    /// A value explicitly chosen by the user in a native picker. The caller
    /// already publishes the selection event, so do not emit it a second
    /// time. Keep the previous draft available to the usual Undo action.
    pub(crate) fn accept_chosen_value(&mut self, value: impl Into<SharedString>, cx: &mut Context<Self>) {
        let value = value.into();
        let end = value.len();
        if self.value != value {
            self.push_edit_checkpoint(InputEditKind::Replace);
            self.value = value;
        }
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.reset_cursor_blink();
        cx.notify();
    }

    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let placeholder = placeholder.into();
        if self.placeholder == placeholder {
            return;
        }
        self.placeholder = placeholder;
        cx.notify();
    }

    fn edit_snapshot(&self) -> InputEditSnapshot {
        InputEditSnapshot {
            value: self.value.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
        }
    }

    fn clear_edit_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_edit_checkpoint_at = None;
        self.last_edit_kind = None;
    }

    fn push_edit_checkpoint(&mut self, kind: InputEditKind) {
        let now = Instant::now();
        let coalesce = self.last_edit_kind == Some(kind)
            && !matches!(kind, InputEditKind::Replace)
            && self.last_edit_checkpoint_at.is_some_and(|last| {
                now.saturating_duration_since(last) <= INPUT_UNDO_COALESCE_WINDOW
            });
        if !coalesce {
            if self.undo_stack.len() >= INPUT_UNDO_LIMIT {
                self.undo_stack.remove(0);
            }
            self.undo_stack.push(self.edit_snapshot());
        }
        self.redo_stack.clear();
        self.last_edit_checkpoint_at = Some(now);
        self.last_edit_kind = Some(kind);
    }

    fn restore_edit_snapshot(&mut self, snapshot: InputEditSnapshot, cx: &mut Context<Self>) {
        self.value = snapshot.value;
        self.selected_range = snapshot.selected_range;
        self.selection_reversed = snapshot.selection_reversed;
        self.marked_range = None;
        self.is_selecting = false;
        self.reset_cursor_blink();
        cx.emit(InputEvent::Change);
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = self.undo_stack.pop() else {
            return;
        };
        let current = self.edit_snapshot();
        if self.redo_stack.len() >= INPUT_UNDO_LIMIT {
            self.redo_stack.remove(0);
        }
        self.redo_stack.push(current);
        self.last_edit_checkpoint_at = None;
        self.last_edit_kind = None;
        self.restore_edit_snapshot(snapshot, cx);
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = self.redo_stack.pop() else {
            return;
        };
        let current = self.edit_snapshot();
        if self.undo_stack.len() >= INPUT_UNDO_LIMIT {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(current);
        self.last_edit_checkpoint_at = None;
        self.last_edit_kind = None;
        self.restore_edit_snapshot(snapshot, cx);
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn update_selection_state(
        &mut self,
        selected_range: Range<usize>,
        selection_reversed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range == selected_range && self.selection_reversed == selection_reversed {
            return;
        }
        self.selected_range = selected_range;
        self.selection_reversed = selection_reversed;
        self.reset_cursor_blink();
        cx.notify();
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let marked_text_changed = self.marked_range.take().is_some();
        self.update_selection_state(offset..offset, false, cx);
        if marked_text_changed {
            cx.notify();
        }
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let marked_text_changed = self.marked_range.take().is_some();
        let mut selected_range = self.selected_range.clone();
        let mut selection_reversed = self.selection_reversed;
        if selection_reversed {
            selected_range.start = offset;
        } else {
            selected_range.end = offset;
        }
        if selected_range.end < selected_range.start {
            selection_reversed = !selection_reversed;
            selected_range = selected_range.end..selected_range.start;
        }
        self.update_selection_state(selected_range, selection_reversed, cx);
        if marked_text_changed {
            cx.notify();
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.value.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.value.len();
        }
        let x = position.x - bounds.left();
        if let Some(preview) = &self.idle_projection {
            let index = preview.line.closest_index_for_x(x);
            // Clicking the visible ellipsis navigates to the complete value's
            // end, not the truncated projection's byte index.
            if index >= preview.prefix_len {
                return self.value.len();
            }
            return index.min(self.value.len());
        }
        line.closest_index_for_x(x + self.horizontal_offset)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        previous_grapheme_boundary(&self.value, offset)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        next_grapheme_boundary(&self.value, offset)
    }

    fn previous_word_boundary(&self, offset: usize) -> usize {
        previous_word_boundary(&self.value, offset)
    }

    fn next_word_boundary(&self, offset: usize) -> usize {
        next_word_boundary(&self.value, offset)
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        offset_from_utf16(&self.value, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        offset_to_utf16(&self.value, offset)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn build_replaced_value(&self, range: &Range<usize>, new_text: &str) -> SharedString {
        let mut value =
            String::with_capacity(self.value.len() - (range.end - range.start) + new_text.len());
        value.push_str(&self.value[..range.start]);
        value.push_str(new_text);
        value.push_str(&self.value[range.end..]);
        SharedString::from(value)
    }

    fn can_reuse_last_layout(
        &self,
        display_text: &SharedString,
        font_size: Pixels,
        font: &Font,
        color: Hsla,
        placeholder_active: bool,
    ) -> bool {
        self.last_layout.is_some()
            && self.last_layout_display_text == *display_text
            && self.last_layout_font_size == Some(font_size)
            && self.last_layout_font.as_ref() == Some(font)
            && self.last_layout_color == Some(color)
            && self.last_layout_placeholder_active == placeholder_active
            && self.last_layout_marked_range == self.marked_range
    }

    fn reset_cursor_blink(&mut self) {
        self.cursor_blink_generation = self.cursor_blink_generation.wrapping_add(1);
        self.cursor_blink_started = Instant::now();
        self.cursor_blink_fallback = None;
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx);
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.end, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.value.len(), cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let offset = if self.selected_range.is_empty() {
            self.previous_word_boundary(self.cursor_offset())
        } else {
            self.selected_range.start
        };
        self.move_to(offset, cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        let offset = if self.selected_range.is_empty() {
            self.next_word_boundary(self.cursor_offset())
        } else {
            self.selected_range.end
        };
        self.move_to(offset, cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_word_boundary(self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_word_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.update_selection_state(0..self.value.len(), false, cx);
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.value.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn backspace_word(&mut self, _: &BackspaceWord, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_word_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_word(&mut self, _: &DeleteWord, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_word_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text.replace('\n', " "), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.value[self.selected_range.clone()].to_string(),
        ));
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.value[self.selected_range.clone()].to_string(),
        ));
        self.replace_text_in_range(None, "", window, cx);
    }

    fn enter(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::PressEnter { secondary: false });
    }

    fn on_key_down(&mut self, _: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.reset_cursor_blink();
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        self.reset_cursor_blink();
        self.focus_handle.focus(window, cx);
        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }
}

impl EntityInputHandler for InputState {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.value[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Utf16Selection> {
        Some(Utf16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|value| self.range_from_utf16(value))
            .or(self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let range = range.start.min(self.value.len())
            ..range
                .end
                .min(self.value.len())
                .max(range.start.min(self.value.len()));
        let normalized_text = normalize_single_line_text(new_text);
        let new_text = normalized_text.as_deref().unwrap_or(new_text);

        let end = range.start + new_text.len();
        let next_value = self.build_replaced_value(&range, new_text);
        let next_selected_range = end..end;
        if self.value == next_value
            && self.selected_range == next_selected_range
            && !self.selection_reversed
            && self.marked_range.is_none()
        {
            return;
        }

        let edit_kind = if new_text.is_empty() {
            InputEditKind::Delete
        } else if range.is_empty() && new_text.graphemes(true).count() == 1 {
            InputEditKind::Insert
        } else {
            InputEditKind::Replace
        };
        self.push_edit_checkpoint(edit_kind);
        self.value = next_value;
        self.selected_range = next_selected_range;
        self.selection_reversed = false;
        self.marked_range = None;
        self.reset_cursor_blink();
        tracing::debug!(
            range_start = range.start,
            range_end = range.end,
            inserted_len = new_text.len(),
            value_len = self.value.len(),
            "input text changed"
        );
        cx.emit(InputEvent::Change);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|value| self.range_from_utf16(value))
            .or(self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let range = range.start.min(self.value.len())
            ..range
                .end
                .min(self.value.len())
                .max(range.start.min(self.value.len()));
        let normalized_text = normalize_single_line_text(new_text);
        let new_text = normalized_text.as_deref().unwrap_or(new_text);

        let next_value = self.build_replaced_value(&range, new_text);
        let next_marked_range =
            (!new_text.is_empty()).then_some(range.start..range.start + new_text.len());
        let next_selected_range = composition_selection(range.start, new_text, new_selected_range_utf16);
        if self.value == next_value
            && self.selected_range == next_selected_range
            && !self.selection_reversed
            && self.marked_range == next_marked_range
        {
            return;
        }

        self.value = next_value;
        self.marked_range = next_marked_range;
        self.selected_range = next_selected_range;
        self.selection_reversed = false;
        self.reset_cursor_blink();
        tracing::debug!(
            range_start = range.start,
            range_end = range.end,
            inserted_len = new_text.len(),
            value_len = self.value.len(),
            marked = self.marked_range.is_some(),
            "input marked text changed"
        );
        cx.emit(InputEvent::Change);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let viewport = self.last_bounds.unwrap_or(bounds);
        let x = |index| {
            (viewport.left() + line.x_for_index(index) - self.horizontal_offset)
                .clamp(viewport.left(), viewport.right())
        };
        Some(Bounds::from_corners(
            point(x(range.start), viewport.top()),
            point(x(range.end), viewport.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let line = self.last_layout.as_ref()?;
        let utf8_index = line.index_for_x(line_point.x + self.horizontal_offset)?;
        Some(self.offset_to_utf16(utf8_index))
    }
}

impl Focusable for InputState {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn previous_grapheme_boundary(value: &str, offset: usize) -> usize {
    value
        .grapheme_indices(true)
        .rev()
        .find_map(|(index, _)| (index < offset).then_some(index))
        .unwrap_or(0)
}

fn next_grapheme_boundary(value: &str, offset: usize) -> usize {
    value
        .grapheme_indices(true)
        .find_map(|(index, _)| (index > offset).then_some(index))
        .unwrap_or(value.len())
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn is_word_separator(segment: &str) -> bool {
    segment
        .chars()
        .all(|character| character.is_whitespace() || !is_word_character(character))
}

fn previous_word_boundary(value: &str, offset: usize) -> usize {
    let mut boundary = offset.min(value.len());
    while boundary > 0 {
        let previous = previous_grapheme_boundary(value, boundary);
        if is_word_separator(&value[previous..boundary]) {
            boundary = previous;
        } else {
            break;
        }
    }
    while boundary > 0 {
        let previous = previous_grapheme_boundary(value, boundary);
        if value[previous..boundary].chars().all(is_word_character) {
            boundary = previous;
        } else {
            break;
        }
    }
    boundary
}

fn next_word_boundary(value: &str, offset: usize) -> usize {
    let mut boundary = offset.min(value.len());
    while boundary < value.len() {
        let next = next_grapheme_boundary(value, boundary);
        if is_word_separator(&value[boundary..next]) {
            boundary = next;
        } else {
            break;
        }
    }
    while boundary < value.len() {
        let next = next_grapheme_boundary(value, boundary);
        if value[boundary..next].chars().all(is_word_character) {
            boundary = next;
        } else {
            break;
        }
    }
    boundary
}

fn offset_to_utf16(value: &str, offset: usize) -> usize {
    let mut utf16_offset = 0;
    for (utf8_offset, character) in value.char_indices() {
        if utf8_offset >= offset {
            break;
        }
        utf16_offset += character.len_utf16();
    }
    utf16_offset
}

fn normalize_single_line_text(text: &str) -> Option<String> {
    text.chars()
        .any(|character| matches!(character, '\r' | '\n'))
        .then(|| {
            text.chars()
                .map(|character| {
                    matches!(character, '\r' | '\n')
                        .then_some(' ')
                        .unwrap_or(character)
                })
                .collect()
        })
}

struct TextElement {
    input: Entity<InputState>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    text_bounds: Bounds<Pixels>,
    line_height: Pixels,
    display_text: SharedString,
    font_size: Pixels,
    font: Font,
    color: Hsla,
    layout_changed: bool,
    placeholder_active: bool,
    marked_range: Option<Range<usize>>,
    cursor_generation: u64,
    horizontal_offset: Pixels,
    idle_projection: Option<IdleProjection>,
}

/// Keep the active caret in the text viewport, never under an accessory.
/// Reuse the old offset until the caret actually crosses the visible edge.
fn caret_scroll_offset(
    viewport: Pixels,
    line_width: Pixels,
    cursor: Pixels,
    previous: Pixels,
) -> Pixels {
    let usable = (viewport - px(CARET_WIDTH)).max(px(0.));
    let maximum = (line_width - usable).max(px(0.));
    let previous = previous.clamp(px(0.), maximum);
    if cursor < previous {
        cursor.clamp(px(0.), maximum)
    } else if cursor > previous + usable {
        (cursor - usable).clamp(px(0.), maximum)
    } else {
        previous
    }
}

/// Shape an ellipsized *display* string using Unicode grapheme boundaries.
/// A real shaped-width check is important for CJK, fallback glyphs and
/// ligatures. Start near the measured visible end and only search smaller
/// prefixes if shaping the replacement suffix changes the width.
fn idle_projection(
    line: &ShapedLine,
    viewport: Pixels,
    font: &Font,
    font_size: Pixels,
    color: Hsla,
    window: &mut Window,
) -> IdleProjection {
    let shape = |text: SharedString, window: &mut Window| {
        let run = TextRun {
            len: text.len(), font: font.clone(), color,
            background_color: None, background_corner_radius: None, background_padding: None,
            underline: None, strikethrough: None,
        };
        window.text_system().shape_line(text, font_size, &[run], None)
    };
    let suffix = shape("…".into(), window);
    let budget = (viewport - suffix.width()).max(px(0.));
    let estimate = line.closest_index_for_x(budget).min(line.text.len());
    let boundaries = line.text.grapheme_indices(true)
        .map(|(index, _)| index)
        .take_while(|index| *index <= estimate)
        .collect::<Vec<_>>();
    let mut best = IdleProjection { width: viewport, prefix_len: 0, line: suffix };
    let mut low = 0;
    let mut high = boundaries.len();
    // The likely fit is normally the last estimated grapheme boundary.
    if let Some(&index) = boundaries.last() {
        let candidate = shape(format!("{}…", &line.text[..index]).into(), window);
        if candidate.width() <= viewport {
            return IdleProjection { width: viewport, prefix_len: index, line: candidate };
        }
        high = high.saturating_sub(1);
    }
    while low < high {
        let mid = low + (high - low) / 2;
        let index = boundaries[mid];
        let candidate = shape(format!("{}…", &line.text[..index]).into(), window);
        if candidate.width() <= viewport {
            best = IdleProjection { width: viewport, prefix_len: index, line: candidate };
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    best
}

fn centered_text_bounds(bounds: Bounds<Pixels>, line_height: Pixels) -> Bounds<Pixels> {
    let text_height = line_height.min(bounds.size.height);
    let text_top = bounds.top() + (bounds.size.height - text_height) / 2.0;
    Bounds::new(
        point(bounds.left(), text_top),
        size(bounds.size.width, text_height),
    )
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        style.min_size.width = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.value.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let is_focused = input.focus_handle.is_focused(window);
        let text_style = window.text_style();
        let line_height = text_style.line_height_in_pixels(window.rem_size());
        let text_bounds = centered_text_bounds(bounds, line_height);
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let theme_colors = theme.colors(now);
        let text_color = theme_colors.text_primary;

        let content_is_empty = content.is_empty();
        let display_text = if content_is_empty {
            input.placeholder.clone()
        } else {
            content.clone()
        };
        let placeholder_alpha = if theme_colors.bg.l < 0.5 { 0.58 } else { 0.54 };
        let text_color = if content_is_empty {
            Hsla {
                a: text_color.a * placeholder_alpha,
                ..text_color
            }
        } else {
            text_color
        };
        let font_size = text_style.font_size.to_pixels(window.rem_size());

        let font = text_style.font();
        let layout_changed = !input.can_reuse_last_layout(
            &display_text, font_size, &font, text_color, content_is_empty,
        );
        let line = if !layout_changed {
            input.last_layout.clone().expect("validated input text layout")
        } else {
            let base_run = TextRun {
                len: display_text.len(),
                font: font.clone(),
                color: text_color,
                background_color: None,
                background_corner_radius: None,
                background_padding: None,
                underline: None,
                strikethrough: None,
            };
    
            let runs = if let Some(marked_range) = input.marked_range.as_ref() {
                vec![
                    TextRun {
                        len: marked_range.start,
                        ..base_run.clone()
                    },
                    TextRun {
                        len: marked_range.end - marked_range.start,
                        underline: Some(UnderlineStyle {
                            color: Some(base_run.color),
                            thickness: px(1.0),
                            wavy: false,
                        }),
                        ..base_run.clone()
                    },
                    TextRun {
                        len: display_text.len() - marked_range.end,
                        ..base_run
                    },
                ]
                .into_iter()
                .filter(|run| run.len > 0)
                .collect()
            } else {
                vec![base_run]
            };
            window.text_system().shape_line(display_text.clone(), font_size, &runs, None)
        };

        let cursor_pos = if content_is_empty { px(0.) } else { line.x_for_index(cursor) };
        let horizontal_offset = if is_focused && !content_is_empty {
            caret_scroll_offset(text_bounds.size.width, line.width(), cursor_pos, input.horizontal_offset)
        } else {
            px(0.)
        };
        let idle_projection = if !is_focused && line.width() > text_bounds.size.width {
            (!layout_changed)
                .then(|| input.idle_projection.as_ref().filter(|projection| projection.width == text_bounds.size.width).cloned())
                .flatten()
                .or_else(|| Some(idle_projection(&line, text_bounds.size.width, &font, font_size, text_color, window)))
        } else { None };
        let text_origin_x = text_bounds.left() - horizontal_offset;
        let cursor_generation = input.cursor_blink_generation;
        let (selection, cursor) = if !is_focused || text_bounds.size.width <= px(0.) {
            (None, None)
        } else if selected_range.is_empty() || content_is_empty {
            let cursor = is_focused.then(|| fill(
                Bounds::new(
                    point(text_origin_x + cursor_pos, text_bounds.top()),
                    size(px(CARET_WIDTH), text_bounds.size.height),
                ),
                theme_colors.accent,
            ));
            (None, cursor)
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            text_origin_x + line.x_for_index(selected_range.start),
                            text_bounds.top(),
                        ),
                        point(
                            text_origin_x + line.x_for_index(selected_range.end),
                            text_bounds.bottom(),
                        ),
                    ),
                    if text_color.l > 0.6 {
                        hsla(214.0, 0.88, 0.68, 0.28)
                    } else {
                        hsla(214.0, 0.88, 0.58, 0.18)
                    },
                )),
                None,
            )
        };

        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            text_bounds,
            line_height,
            display_text,
            font_size,
            font,
            color: text_color,
            layout_changed,
            placeholder_active: content_is_empty,
            marked_range: input.marked_range.clone(),
            cursor_generation,
            horizontal_offset,
            idle_projection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.set_input_handler(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if self.input.read(cx).neutral_focus_frame && focus_handle.is_focused(window) {
            // Paint the neutral shell's outline alongside the caret so it
            // follows actual focus on retained text without invalidating
            // the enclosing modal or adding layout work.
            let focus = cx.global::<ThemeState>().colors(window.animation_time()).accent;
            let inset = px(11.);
            let frame = Bounds::new(
                point(bounds.origin.x - inset, bounds.origin.y),
                size(bounds.size.width + inset * 2., bounds.size.height),
            );
            window.paint_quad(gpui::quad(
                frame,
                px(9.),
                gpui::transparent_black(),
                gpui::Edges { top: px(1.25), right: px(1.25), bottom: px(1.25), left: px(1.25) },
                focus.alpha(0.75),
                gpui::BorderStyle::Solid,
            ));
        }
        let text_bounds = prepaint.text_bounds;
        let line_height = prepaint.line_height;
        let line = prepaint
            .line
            .take()
            .expect("input line layout should exist");
        let layout_changed = prepaint.layout_changed;
        let input = self.input.read(cx);
        let translation = input.caret_motion.apply(
            &mut prepaint.cursor,
            text_bounds,
            prepaint.cursor_generation,
            window,
        );
        let geometry_changed = {
            input.last_bounds != Some(text_bounds)
                || input.horizontal_offset != prepaint.horizontal_offset
                || input.idle_projection.as_ref().map(|projection| (projection.width, projection.prefix_len))
                    != prepaint.idle_projection.as_ref().map(|projection| (projection.width, projection.prefix_len))
        };
        // The shell's clip includes its buttons; the editable region does not.
        // Scope glyphs, selection and blinking caret to the measured text
        // slot. The trailing control is a distinct sibling hitbox.
        window.with_content_mask(Some(ContentMask::new(bounds)), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection);
            }
            let visual_line = prepaint.idle_projection.as_ref().map_or(&line, |projection| &projection.line);
            let origin = point(text_bounds.left() - prepaint.horizontal_offset, text_bounds.top());
            let _ = visual_line.paint(origin, line_height, window, cx);
            if focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                if window.supports_blinking_quad() {
                    if self.input.read(cx).cursor_blink_fallback.is_some() {
                        self.input.update(cx, |state, _| state.cursor_blink_fallback = None);
                    }
                    window.with_global_id(ElementId::View(self.input.entity_id()), |_, window| {
                        window.paint_blinking_quad_with_translation(
                            ("input-caret", prepaint.cursor_generation),
                            cursor, CURSOR_BLINK_HALF_PERIOD, translation,
                        );
                    });
                } else {
                    // Captured paints cannot carry a scene track. Wake only the
                    // focused input at a blink edge, not at the display rate.
                    let state = self.input.read(cx);
                    let elapsed_ms = state.cursor_blink_started.elapsed().as_millis();
                    let half_ms = CURSOR_BLINK_HALF_PERIOD.as_millis();
                    if (elapsed_ms / half_ms) % 2 == 0 {
                        window.paint_quad(cursor);
                    }
                    if state.cursor_blink_fallback.is_none() {
                        let delay = Duration::from_millis((half_ms - elapsed_ms % half_ms) as u64);
                        let generation = prepaint.cursor_generation;
                        let task = cx.spawn({
                            let weak = self.input.downgrade();
                            async move |cx| {
                                cx.background_executor().timer(delay).await;
                                let _ = weak.update(cx, |state, cx| {
                                    if state.cursor_blink_generation == generation {
                                        state.cursor_blink_fallback = None;
                                        cx.notify();
                                    }
                                });
                            }
                        });
                        self.input.update(cx, |state, _| state.cursor_blink_fallback = Some(task));
                    }
                }
            }
        });
        if layout_changed || geometry_changed {
            self.input.update(cx, |input, _cx| {
                if layout_changed {
                    input.last_layout = Some(line);
                    input.last_layout_display_text = prepaint.display_text.clone();
                    input.last_layout_marked_range = prepaint.marked_range.clone();
                    input.last_layout_font_size = Some(prepaint.font_size);
                    input.last_layout_font = Some(prepaint.font.clone());
                    input.last_layout_color = Some(prepaint.color);
                    input.last_layout_placeholder_active = prepaint.placeholder_active;
                }
                input.last_bounds = Some(text_bounds);
                input.horizontal_offset = prepaint.horizontal_offset;
                input.idle_projection = prepaint.idle_projection.take();
            });
        }
    }
}

impl Render for InputState {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("Input")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::backspace_word))
            .on_action(cx.listener(Self::delete_word))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::enter))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .h_full()
            .w_full()
            .min_w(px(0.))
            .child(TextElement { input: cx.entity() })
    }
}

#[derive(IntoElement)]
pub struct Input {
    state: Entity<InputState>,
    base: gpui::Div,
    prefix: Option<gpui::AnyElement>,
    appearance: bool,
    neutral_shell: bool,
    bordered: bool,
    focus_bordered: bool,
    cleanable: bool,
    value_tooltip: bool,
    size: InputSize,
}

impl Input {
    pub fn new(state: &Entity<InputState>) -> Self {
        Self {
            state: state.clone(),
            base: div(),
            prefix: None,
            appearance: true,
            neutral_shell: false,
            bordered: true,
            focus_bordered: true,
            cleanable: false,
            value_tooltip: false,
            size: InputSize::Medium,
        }
    }

    pub fn appearance(mut self, appearance: bool) -> Self {
        self.appearance = appearance;
        self
    }

    /// Matte field from the HTML dialogs: same padding and focus treatment
    /// whether this is a wide rename field or an inline settings value.
    pub(crate) fn neutral_shell(mut self) -> Self {
        self.neutral_shell = true;
        self
    }

    pub fn bordered(mut self, bordered: bool) -> Self {
        self.bordered = bordered;
        self
    }

    pub fn focus_bordered(mut self, focus_bordered: bool) -> Self {
        self.focus_bordered = focus_bordered;
        self
    }

    pub fn cleanable(mut self, cleanable: bool) -> Self {
        self.cleanable = cleanable;
        self
    }

    /// Opt-in for non-secret paths and other long values. A hover reveals
    /// the unabridged value without mutating or replacing the edit control.
    pub(crate) fn value_tooltip(mut self, enabled: bool) -> Self {
        self.value_tooltip = enabled;
        self
    }

    pub fn prefix(mut self, prefix: impl IntoElement) -> Self {
        self.prefix = Some(prefix.into_any_element());
        self
    }

    pub fn with_size(mut self, size: InputSize) -> Self {
        self.size = size;
        self
    }
}

impl Styled for Input {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.base.style()
    }
}

impl RenderOnce for Input {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (value, is_focused) = {
            let snapshot = self.state.read(cx);
            (snapshot.value(), snapshot.focus_handle.is_focused(window))
        };
        let has_value = !value.is_empty();

        let metrics = self.size.metrics();
        let theme = cx.global::<ThemeState>();
        let theme_colors = theme.colors(window.animation_time());
        let shell_background = theme_colors.canvas_field;
        let shell_border = theme_colors.border;
        let focus_border = Hsla {
            a: 0.45,
            ..theme_colors.accent
        };
        let clear_color = Hsla {
            a: 0.88,
            ..theme_colors.text_muted
        };
        let show_shell = self.appearance || self.bordered || (self.focus_bordered && is_focused);
        let state = self.state.clone();
        let neutral_focus = (self.neutral_shell
            || (self.appearance && self.prefix.is_none() && !self.cleanable))
            && self.focus_bordered;
        if state.read(cx).neutral_focus_frame != neutral_focus {
            state.update(cx, |state, _| state.neutral_focus_frame = neutral_focus);
        }

        let mut input = self
            .base
            .flex()
            .items_center()
            .gap(px(metrics.gap))
            .min_w(px(0.0))
            .text_size(px(metrics.text_size))
            .overflow_hidden();

        if self.neutral_shell {
            input = input
                .h(px(38.))
                .px(px(11.))
                .pr(px(if self.cleanable { 4. } else { 11. }))
                .rounded(px(10.))
                .text_size(px(13.))
                .bg(theme_colors.canvas_field)
                .border_1()
                .border_color(theme_colors.border);
        } else if self.appearance {
            // The full-height text slot needs a definite default height.
            input
                .style()
                .size
                .height
                .get_or_insert(px(metrics.height).into());
            let right_padding = if self.cleanable { 4. } else { metrics.padding_x };
            input = input
                .min_h(px(metrics.height))
                .px(px(metrics.padding_x))
                .pr(px(right_padding))
                .py(px(0.0))
                .rounded(px(metrics.radius))
                .bg(shell_background);
        } else if show_shell {
            input = input.rounded(px(metrics.radius));
        }

        if !self.neutral_shell && (self.bordered || (self.focus_bordered && is_focused)) {
            input = input
                .border_1()
                .border_color(if is_focused && self.focus_bordered {
                    focus_border
                } else {
                    shell_border
                });
        }

        if let Some(prefix) = self.prefix {
            input = input.child(
                div()
                    .flex_none()
                    .h_full()
                    .mr(px(2.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(prefix),
            );
        }

        let text_slot = div()
            .id(("input-text-viewport", state.entity_id()))
            .flex_1().min_w(px(0.0)).h_full()
            .child(self.state);
        #[cfg(test)]
        let text_slot = text_slot.debug_selector(|| "input-text-viewport".to_owned());
        let text_slot = if self.value_tooltip && !is_focused && has_value {
            crate::ui::components::tooltip::Tooltip::new(value).attach(text_slot)
        } else { text_slot };
        input = input.child(text_slot);

        // The clear affordance is an ordinary, fixed trailing layout slot, not
        // an overlay over the text/IME hitbox. Keeping the slot also when empty
        // prevents the cursor and available text width from jumping during input.
        if self.cleanable {
            let slot = div()
                .flex_none()
                .size(px(metrics.clear_slot))
                .flex()
                .items_center()
                .justify_center();
            #[cfg(test)]
            let slot = slot.debug_selector(|| "input-clear-slot".to_owned());
            input = if has_value {
                let clear = crate::ui::components::button::command(
                    &theme_colors, ("input-clear", state.entity_id()), false,
                )
                    .size(px(metrics.clear_slot))
                    .p_0()
                    .rounded(px(6.))
                    .bg(gpui::transparent_black())
                    .child(crate::ui::components::icon::themed_icon(
                        lucide_gpui::icon!(x), metrics.clear_icon, clear_color,
                    ))
                    .on_click(move |event, window, cx| {
                        if !event.standard_click() { return; }
                        state.update(cx, |input, cx| {
                            let range = input.range_to_utf16(&(0..input.value.len()));
                            // Treat clear as a real user edit, including undo.
                            input.last_edit_kind = None;
                            input.last_edit_checkpoint_at = None;
                            input.replace_text_in_range(Some(range), "", window, cx);
                            input.focus_handle.focus(window, cx);
                        });
                        cx.stop_propagation();
                    });
                input.child(
                    slot.child(crate::ui::components::tooltip::Tooltip::new(
                        crate::t!("Common.input_clear"),
                    ).attach(clear)),
                )
            } else {
                input.child(slot)
            };
        }


        input
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grapheme_navigation_keeps_emoji_cluster_together() {
        let value = "a👍🏽b";
        let emoji_end = "a👍🏽".len();

        assert_eq!(previous_grapheme_boundary(value, value.len()), emoji_end);
        assert_eq!(next_grapheme_boundary(value, 1), emoji_end);
    }

    #[test]
    fn word_navigation_skips_separators() {
        let value = "hello, world";

        assert_eq!(previous_word_boundary(value, value.len()), 7);
        assert_eq!(next_word_boundary(value, 0), 5);
        assert_eq!(next_word_boundary(value, 6), 12);
    }

    #[test]
    fn utf16_offsets_handle_non_bmp_characters() {
        let value = "A😀中";

        assert_eq!(offset_to_utf16(value, 5), 3);
        assert_eq!(offset_from_utf16(value, 3), 5);
        assert_eq!(offset_to_utf16(value, value.len()), 4);
    }

    #[test]
    fn single_line_normalization_replaces_line_breaks() {
        assert_eq!(
            normalize_single_line_text("one\r\ntwo").as_deref(),
            Some("one  two")
        );
        assert!(normalize_single_line_text("one two").is_none());
    }

    #[test]
    fn long_input_keeps_caret_in_view_without_jumping_or_losing_suffix_space() {
        let end = caret_scroll_offset(px(100.), px(240.), px(240.), px(0.));
        assert_eq!(end, px(141.5));
        assert_eq!(caret_scroll_offset(px(100.), px(240.), px(200.), end), end);
        assert_eq!(caret_scroll_offset(px(100.), px(240.), px(0.), end), px(0.));
        assert_eq!(caret_scroll_offset(px(300.), px(240.), px(240.), end), px(0.));
        assert_eq!(caret_scroll_offset(px(50.), px(240.), px(240.), end), px(191.5));
        assert_eq!(caret_scroll_offset(px(100.), px(10.), px(10.), end), px(0.));
    }

    struct InputViewportFixture {
        input: Entity<InputState>,
    }

    impl Render for InputViewportFixture {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(window.bounds().size.width - px(20.)).child(
                Input::new(&self.input).cleanable(true).value_tooltip(true).w_full(),
            )
        }
    }

    #[gpui::test]
    fn ime_caret_is_relative_to_composition_while_typing(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(|cx| cx.set_global(ThemeState::default()));
        let (view, visual) = cx.add_window_view(|window, cx| InputViewportFixture {
            input: cx.new(|cx| InputState::new(window, cx)),
        });
        visual.update(|window, cx| {
            let input = view.read(cx).input.clone();
            input.update(cx, |state, cx| {
                state.replace_text_in_range(None, "A", window, cx);
                state.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
                assert_eq!(state.selected_range, 3..3);
                state.replace_and_mark_text_in_range(None, "𠀀你", Some(2..2), window, cx);
                assert_eq!(state.marked_range, Some(1..8));
                assert_eq!(state.selected_range, 5..5);
                state.replace_text_in_range(None, "你", window, cx);
                assert_eq!(state.value().as_ref(), "A你");
                assert_eq!(state.selected_range, 4..4);
                assert_eq!(state.marked_range, None);
            });
        });
    }

    #[gpui::test]
    fn editable_text_and_clear_are_separate_at_multiple_dpi_scales(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext as _, Modifiers};
        let value = "D:\\测试资源\\很长的目录\\🌏资源翻译\\WorldPort\\another-folder\\level.dat";
        let expected = value.to_owned();
        cx.update(|app| {
            app.set_global(ThemeState::default());
            init(app);
        });
        let (fixture, window) = cx.add_window_view(move |window, cx| {
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_text(value, cx);
                input
            });
            InputViewportFixture { input }
        });
        for (width, scale) in [(330., 1.), (260., 1.5), (210., 2.)] {
            window.simulate_resize(size(px(width), px(130.)));
            window.simulate_scale_factor_change(scale);
            let text = window.debug_bounds("input-text-viewport").unwrap();
            let clear = window.debug_bounds("input-clear-slot").unwrap();
            assert!(text.right() + px(2.) <= clear.left());
            assert_eq!(clear.size.width, px(28.));
            window.update(|_, cx| {
                let input = fixture.read(cx).input.read(cx);
                let preview = input.idle_projection.as_ref().expect("long unfocused projection");
                assert!(preview.line.width() <= text.size.width);
                assert!(expected.is_char_boundary(preview.prefix_len));
                assert!(expected.grapheme_indices(true).any(|(index, _)| index == preview.prefix_len));
                assert_eq!(input.value().as_ref(), expected);
            });
        }
        let text = window.debug_bounds("input-text-viewport").unwrap();
        let clear = window.debug_bounds("input-clear-slot").unwrap();
        window.simulate_click(text.center(), Modifiers::none());
        window.simulate_keystrokes("end ctrl-a ctrl-c");
        window.update(|_, cx| {
            let state = fixture.read(cx).input.read(cx);
            assert!(state.idle_projection.is_none());
            assert!(state.horizontal_offset > px(0.));
            assert_eq!(state.selected_range, 0..expected.len());
            assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some(expected.as_str()));
        });
        window.simulate_click(clear.center(), Modifiers::none());
        window.update(|_, cx| assert!(fixture.read(cx).input.read(cx).value().is_empty()));
        window.simulate_keystrokes("ctrl-z");
        window.update(|_, cx| assert_eq!(fixture.read(cx).input.read(cx).value().as_ref(), expected));
    }
}
