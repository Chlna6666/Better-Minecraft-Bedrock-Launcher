use super::caret::CaretMotion;
use super::text_selection::{composition_selection, utf8_offset_for_utf16};
use crate::ui::theme::ThemeColors;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DecorationRun, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font,
    GlobalElementId, Hsla, InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, LayoutId, LineLayout,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement, Pixels,
    Point, ScrollWheelEvent, ShapedLine, SharedString, Size, StatefulInteractiveElement as _,
    Style, Styled, TextAlign, TextRun, UnderlineStyle, Utf16Selection, Window, actions, black, div, fill,
    hsla, point, px, relative, size,
};
use std::cell::RefCell;
use std::collections::BinaryHeap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;

const HORIZONTAL_PADDING: f32 = 12.0;
const VERTICAL_PADDING: f32 = 10.0;
const GUTTER_GAP: f32 = 10.0;
const NUMBER_PADDING: f32 = 10.0;
const NUMBER_FONT_SIZE: f32 = 12.0;
const CODE_FONT_SIZE: f32 = 14.0;
const CODE_LINE_HEIGHT: f32 = 21.0;
const INDENT_TEXT: &str = "  ";
const CURSOR_BLINK_HALF_PERIOD: Duration = Duration::from_millis(500);
const MAX_EDIT_HISTORY: usize = 128;
const FOLD_MARKER_WIDTH: f32 = 18.0;
const FOLD_NUMBER_GAP: f32 = 3.0;
// The hit lane is wider than the drawn thumb. Reserve it only on overflowing axes.
const SCROLLBAR_LANE: f32 = 12.0;
const SCROLLBAR_MARGIN: f32 = 4.0;
const SCROLLBAR_MIN_THUMB: f32 = 32.0;

actions!(
    code_editor,
    [
        EditorBackspace,
        EditorDelete,
        EditorLeft,
        EditorRight,
        EditorUp,
        EditorDown,
        EditorSelectLeft,
        EditorSelectRight,
        EditorSelectUp,
        EditorSelectDown,
        EditorSelectAll,
        EditorHome,
        EditorEnd,
        EditorEnter,
        EditorIndent,
        EditorOutdent,
        EditorPaste,
        EditorCut,
        EditorCopy,
        EditorUndo,
        EditorRedo,
        EditorSave,
        EditorFormat,
    ]
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeEditorLanguage {
    Auto,
    JsonNbt,
    GenericCode,
    PlainText,
}

#[derive(Clone)]
pub enum CodeEditorEvent {
    Change,
    PointerInteractionStarted,
    PointerInteractionEnded,
    SaveRequested,
    FormatRequested,
}

#[derive(Clone, Copy)]
struct LineRange {
    start: usize,
    end: usize,
}

#[derive(Clone)]
struct EditSnapshot {
    value: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

#[derive(Clone, Copy)]
struct VisualLine {
    range: LineRange,
    source_line: usize,
    foldable: bool,
    folded: bool,
}

#[derive(Clone, Copy)]
struct FoldRegion {
    start_line: usize,
    end_line: usize,
}

#[derive(Clone, Copy)]
struct HighlightRange {
    start: usize,
    end: usize,
    color: Hsla,
}

#[derive(Clone, Copy)]
struct DiagnosticRange {
    start: usize,
    end: usize,
    color: Hsla,
}

#[derive(Clone, Copy)]
struct SyntaxPalette {
    key: Hsla,
    string: Hsla,
    number: Hsla,
    keyword: Hsla,
    function: Hsla,
    punctuation: Hsla,
    comment: Hsla,
    diagnostic: Hsla,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScrollbarAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy)]
struct ScrollbarDrag {
    axis: ScrollbarAxis,
    pointer_origin: Point<Pixels>,
    scroll_origin: Point<Pixels>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CodeEditorPointerRelease {
    interaction: bool,
    scrollbar_drag: bool,
}

pub struct CodeEditorState {
    focus_handle: FocusHandle,
    language: CodeEditorLanguage,
    value: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_bounds: Option<Bounds<Pixels>>,
    last_line_ranges: Arc<Vec<LineRange>>,
    last_visual_lines: Arc<Vec<VisualLine>>,
    last_line_layouts: Arc<Vec<Arc<LineLayout>>>,
    last_diagnostic_ranges: Arc<Vec<DiagnosticRange>>,
    last_highlights: Arc<Vec<HighlightRange>>,
    layout_revision: u64,
    last_layout_revision: u64,
    last_layout_value: SharedString,
    last_layout_language: CodeEditorLanguage,
    last_layout_colors: Option<ThemeColors>,
    code_typeface: RefCell<CodeTypeface>,
    last_layout_font: Option<Font>,
    last_layout_font_size: Pixels,
    last_content_width: Pixels,
    last_line_height: Pixels,
    last_gutter_width: Pixels,
    is_selecting: bool,
    caret_motion: CaretMotion,
    cursor_generation: u64,
    preferred_x: Option<Pixels>,
    undo_stack: Vec<EditSnapshot>,
    redo_stack: Vec<EditSnapshot>,
    collapsed_lines: Vec<usize>,
    scroll_offset: Point<Pixels>,
    content_size: Size<Pixels>,
    viewport_size: Size<Pixels>,
    pending_cursor_reveal: bool,
    scrollbar_drag: Option<ScrollbarDrag>,
    hovered_scrollbar: Option<ScrollbarAxis>,
    hovered_gutter_line: Option<usize>,
}

impl EventEmitter<CodeEditorEvent> for CodeEditorState {}

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", EditorBackspace, Some("CodeEditor")),
        KeyBinding::new("delete", EditorDelete, Some("CodeEditor")),
        KeyBinding::new("left", EditorLeft, Some("CodeEditor")),
        KeyBinding::new("right", EditorRight, Some("CodeEditor")),
        KeyBinding::new("up", EditorUp, Some("CodeEditor")),
        KeyBinding::new("down", EditorDown, Some("CodeEditor")),
        KeyBinding::new("shift-left", EditorSelectLeft, Some("CodeEditor")),
        KeyBinding::new("shift-right", EditorSelectRight, Some("CodeEditor")),
        KeyBinding::new("shift-up", EditorSelectUp, Some("CodeEditor")),
        KeyBinding::new("shift-down", EditorSelectDown, Some("CodeEditor")),
        KeyBinding::new("home", EditorHome, Some("CodeEditor")),
        KeyBinding::new("end", EditorEnd, Some("CodeEditor")),
        KeyBinding::new("enter", EditorEnter, Some("CodeEditor")),
        KeyBinding::new("tab", EditorIndent, Some("CodeEditor")),
        KeyBinding::new("shift-tab", EditorOutdent, Some("CodeEditor")),
        KeyBinding::new("ctrl-a", EditorSelectAll, Some("CodeEditor")),
        KeyBinding::new("ctrl-v", EditorPaste, Some("CodeEditor")),
        KeyBinding::new("ctrl-c", EditorCopy, Some("CodeEditor")),
        KeyBinding::new("ctrl-x", EditorCut, Some("CodeEditor")),
        KeyBinding::new("ctrl-z", EditorUndo, Some("CodeEditor")),
        KeyBinding::new("ctrl-y", EditorRedo, Some("CodeEditor")),
        KeyBinding::new("ctrl-shift-z", EditorRedo, Some("CodeEditor")),
        KeyBinding::new("ctrl-s", EditorSave, Some("CodeEditor")),
        KeyBinding::new("ctrl-shift-f", EditorFormat, Some("CodeEditor")),
    ]);
}

impl CodeEditorState {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            language: CodeEditorLanguage::Auto,
            value: SharedString::from(""),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_bounds: None,
            last_line_ranges: Arc::new(Vec::new()),
            last_visual_lines: Arc::new(Vec::new()),
            last_line_layouts: Arc::new(Vec::new()),
            last_diagnostic_ranges: Arc::new(Vec::new()),
            last_highlights: Arc::new(Vec::new()),
            layout_revision: 1,
            last_layout_revision: 0,
            last_layout_value: SharedString::default(),
            last_layout_language: CodeEditorLanguage::Auto,
            last_layout_colors: None,
            code_typeface: RefCell::default(),
            last_layout_font: None,
            last_layout_font_size: px(0.0),
            last_content_width: px(0.),
            last_line_height: px(20.0),
            last_gutter_width: px(0.0),
            is_selecting: false,
            caret_motion: CaretMotion::default(),
            cursor_generation: 0,
            preferred_x: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            collapsed_lines: Vec::new(),
            scroll_offset: point(px(0.0), px(0.0)),
            content_size: size(px(0.), px(0.0)),
            viewport_size: size(px(0.0), px(0.0)),
            pending_cursor_reveal: false,
            scrollbar_drag: None,
            hovered_scrollbar: None,
            hovered_gutter_line: None,
        }
    }

    pub fn plain_text(cx: &mut Context<Self>) -> Self {
        let mut state = Self::new(cx);
        state.language = CodeEditorLanguage::PlainText;
        state.last_gutter_width = px(0.);
        state
    }

    fn text_inset(&self, gutter: Pixels) -> Pixels {
        if self.language == CodeEditorLanguage::PlainText {
            px(11.)
        } else {
            gutter + px(GUTTER_GAP)
        }
    }

    pub fn value(&self) -> SharedString {
        self.value.clone()
    }

    pub fn set_language(&mut self, language: CodeEditorLanguage, cx: &mut Context<Self>) {
        if self.language == language {
            return;
        }
        self.language = language;
        self.invalidate_layout();
        cx.notify();
    }

    pub fn set_value(&mut self, value: impl Into<SharedString>, cx: &mut Context<Self>) {
        let value = value.into();
        let end = value.len();
        self.caret_motion.reset();
        self.value = value;
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.preferred_x = None;
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.collapsed_lines.clear();
        self.invalidate_layout();
        // Replacing the document starts at its first line, never at a stale caret
        // geometry left by the previous document.
        self.pending_cursor_reveal = false;
        self.scroll_offset = point(px(0.), px(0.));
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn invalidate_layout(&mut self) {
        self.layout_revision = self.layout_revision.saturating_add(1);
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = offset.min(self.value.len());
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.preferred_x = None;
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = offset.min(self.value.len());
        let mut next_range = self.selected_range.clone();
        let mut next_reversed = self.selection_reversed;
        if next_reversed {
            next_range.start = offset;
        } else {
            next_range.end = offset;
        }
        if next_range.end < next_range.start {
            next_reversed = !next_reversed;
            next_range = next_range.end..next_range.start;
        }
        self.selected_range = next_range;
        self.selection_reversed = next_reversed;
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn update_selection_state(
        &mut self,
        selected_range: Range<usize>,
        selection_reversed: bool,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = selected_range;
        self.selection_reversed = selection_reversed;
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn cursor_content_position(&self, offset: usize) -> Option<Point<Pixels>> {
        if self.last_line_ranges.is_empty() || self.last_line_layouts.is_empty() {
            return None;
        }

        let line_index = line_index_for_offset(&self.last_line_ranges, offset);
        let layout = self.last_line_layouts.get(line_index)?;
        let line = self.last_line_ranges.get(line_index)?;
        let local_index = offset.saturating_sub(line.start).min(line.end - line.start);

        Some(point(
            self.text_inset(self.last_gutter_width)
                + layout.x_for_index(local_index),
            px(VERTICAL_PADDING) + self.last_line_height * line_index as f32,
        ))
    }

    fn max_scroll_offset(&self) -> Point<Pixels> {
        point(
            (self.content_size.width - self.viewport_size.width).max(px(0.0)),
            (self.content_size.height - self.viewport_size.height).max(px(0.0)),
        )
    }

    fn clamp_scroll_offset(&mut self) {
        self.scroll_offset =
            clamp_scroll_offset(self.scroll_offset, self.content_size, self.viewport_size);
    }

    fn scroll_by(&mut self, delta: Point<Pixels>, cx: &mut Context<Self>) {
        let previous = self.scroll_offset;
        self.scroll_offset.x += delta.x;
        self.scroll_offset.y += delta.y;
        self.clamp_scroll_offset();
        if self.scroll_offset != previous {
            cx.notify();
        }
    }

    fn ensure_cursor_visible(&mut self) {
        // Text edits and IME composition arrive before layout. Reveal once using
        // the same shaped lines that will paint this revision, not the old text.
        if self.last_layout_revision != self.layout_revision {
            self.pending_cursor_reveal = true;
            return;
        }
        let Some(cursor_position) = self.cursor_content_position(self.cursor_offset()) else {
            return;
        };
        self.reveal_cursor_position(cursor_position, self.last_gutter_width, self.last_line_height);
    }

    fn reveal_cursor_position(
        &mut self,
        cursor_position: Point<Pixels>,
        gutter_width: Pixels,
        line_height: Pixels,
    ) {
        let viewport = self.viewport_size;
        if viewport.width <= px(0.0) || viewport.height <= px(0.0) {
            return;
        }

        let current_offset = self.scroll_offset;
        let mut target_x = current_offset.x;
        let mut target_y = current_offset.y;
        let max_offset = self.max_scroll_offset();
        let text_left = self.text_inset(gutter_width);
        let vertical_padding = line_height.min(((viewport.height - line_height) * 0.5).max(px(0.)));
        let cursor_right = cursor_position.x + px(2.0);
        let cursor_bottom = cursor_position.y + line_height;

        let revealed_x = reveal_cursor_left(cursor_position.x, target_x, text_left);
        if revealed_x != target_x {
            target_x = revealed_x;
        } else if cursor_right > target_x + viewport.width - px(36.0) {
            target_x = (cursor_right - viewport.width + px(36.0)).max(px(0.0));
        }

        if cursor_position.y < target_y + vertical_padding {
            target_y = (cursor_position.y - vertical_padding).max(px(0.0));
        } else if cursor_bottom > target_y + viewport.height - vertical_padding {
            target_y = (cursor_bottom - viewport.height + vertical_padding).max(px(0.0));
        }

        target_x = target_x.min(max_offset.x).max(px(0.0));
        target_y = target_y.min(max_offset.y).max(px(0.0));

        if target_x != current_offset.x || target_y != current_offset.y {
            self.scroll_offset = point(target_x, target_y);
        }
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.value
            .as_ref()
            .grapheme_indices(true)
            .rev()
            .find_map(|(index, _)| (index < offset).then_some(index))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.value
            .as_ref()
            .grapheme_indices(true)
            .find_map(|(index, _)| (index > offset).then_some(index))
            .unwrap_or(self.value.len())
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        utf8_offset_for_utf16(&self.value, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for character in self.value.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += character.len_utf8();
            utf16_offset += character.len_utf16();
        }
        utf16_offset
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

    fn snapshot(&self) -> EditSnapshot {
        EditSnapshot {
            value: self.value.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
        }
    }

    fn push_undo_snapshot(&mut self) {
        self.undo_stack.push(self.snapshot());
        if self.undo_stack.len() > MAX_EDIT_HISTORY {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn restore_snapshot(&mut self, snapshot: EditSnapshot, cx: &mut Context<Self>) {
        self.value = snapshot.value;
        self.selected_range = snapshot.selected_range;
        self.selection_reversed = snapshot.selection_reversed;
        self.marked_range = None;
        self.preferred_x = None;
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.invalidate_layout();
        self.ensure_cursor_visible();
        cx.emit(CodeEditorEvent::Change);
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.undo_stack.pop() else {
            return;
        };
        self.redo_stack.push(self.snapshot());
        self.restore_snapshot(snapshot, cx);
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.redo_stack.pop() else {
            return;
        };
        self.undo_stack.push(self.snapshot());
        self.restore_snapshot(snapshot, cx);
    }

    fn replace_range_with_history(
        &mut self,
        range: Range<usize>,
        new_text: &str,
        record_history: bool,
        cx: &mut Context<Self>,
    ) {
        if self.value[range.clone()] == *new_text {
            return;
        }
        if record_history {
            self.push_undo_snapshot();
        }
        let end = range.start + new_text.len();
        self.value = self.build_replaced_value(&range, new_text);
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.preferred_x = None;
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.invalidate_layout();
        self.ensure_cursor_visible();
        cx.emit(CodeEditorEvent::Change);
        cx.notify();
    }

    fn replace_range(&mut self, range: Range<usize>, new_text: &str, cx: &mut Context<Self>) {
        self.replace_range_with_history(range, new_text, true, cx);
    }

    fn copy_selection(&self, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.value[self.selected_range.clone()].to_string(),
        ));
    }

    fn cut_selection(&mut self, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.value[self.selected_range.clone()].to_string(),
        ));
        self.replace_range(self.selected_range.clone(), "", cx);
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_range(self.selected_range.clone(), &text, cx);
        }
    }

    fn move_left(&mut self, selecting: bool, cx: &mut Context<Self>) {
        self.preferred_x = None;
        if self.selected_range.is_empty() {
            let offset = self.previous_boundary(self.cursor_offset());
            if selecting {
                self.select_to(offset, cx);
            } else {
                self.move_to(offset, cx);
            }
            return;
        }

        if selecting {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx);
        }
    }

    fn move_right(&mut self, selecting: bool, cx: &mut Context<Self>) {
        self.preferred_x = None;
        if self.selected_range.is_empty() {
            let offset = self.next_boundary(self.cursor_offset());
            if selecting {
                self.select_to(offset, cx);
            } else {
                self.move_to(offset, cx);
            }
            return;
        }

        if selecting {
            self.select_to(self.next_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.end, cx);
        }
    }

    fn move_home(&mut self, selecting: bool, document_edge: bool, cx: &mut Context<Self>) {
        let lines = collect_line_ranges(self.value.as_ref());
        let target = if document_edge {
            0
        } else {
            let line_index = line_index_for_offset(&lines, self.cursor_offset());
            lines[line_index].start
        };
        self.preferred_x = None;
        if selecting {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
    }

    fn move_end(&mut self, selecting: bool, document_edge: bool, cx: &mut Context<Self>) {
        let lines = collect_line_ranges(self.value.as_ref());
        let target = if document_edge {
            self.value.len()
        } else {
            let line_index = line_index_for_offset(&lines, self.cursor_offset());
            lines[line_index].end
        };
        self.preferred_x = None;
        if selecting {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
    }

    fn move_vertical(&mut self, selecting: bool, direction: isize, cx: &mut Context<Self>) {
        let offset = self.cursor_offset();
        let fresh = self.last_layout_revision == self.layout_revision && !self.last_line_ranges.is_empty();
        let fallback;
        let lines = if fresh {
            self.last_line_ranges.as_slice()
        } else {
            // Input can run ahead of the next layout. Never index the current text
            // using the preceding revision's UTF-8 boundaries.
            fallback = collect_line_ranges(&self.value);
            fallback.as_slice()
        };
        let row = line_index_for_offset(lines, offset);
        let next = row.saturating_add_signed(direction).min(lines.len() - 1);
        if next == row && !selecting && self.selected_range.is_empty() {
            return;
        }
        let from = lines[row];
        let to = lines[next];
        let (target, preferred_x) = if fresh {
            let x = self.preferred_x.unwrap_or_else(|| {
                let local = offset.saturating_sub(from.start).min(from.end - from.start);
                self.last_line_layouts[row].x_for_index(local)
            });
            let col = self.last_line_layouts[next].closest_index_for_x(x);
            (to.start + col.min(to.end - to.start), Some(x))
        } else {
            let column = grapheme_column(&self.value, from.start, offset);
            (offset_for_grapheme_column(&self.value, to.start, to.end, column), None)
        };
        if selecting {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
        // Moving across a short row should not lose the column on the next long row.
        self.preferred_x = preferred_x;
    }

    fn backspace(&mut self, cx: &mut Context<Self>) {
        self.preferred_x = None;
        if self.selected_range.is_empty() {
            let offset = self.previous_boundary(self.cursor_offset());
            self.replace_range(offset..self.cursor_offset(), "", cx);
        } else {
            self.replace_range(self.selected_range.clone(), "", cx);
        }
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        self.preferred_x = None;
        if self.selected_range.is_empty() {
            let offset = self.next_boundary(self.cursor_offset());
            self.replace_range(self.cursor_offset()..offset, "", cx);
        } else {
            self.replace_range(self.selected_range.clone(), "", cx);
        }
    }

    fn insert_newline(&mut self, cx: &mut Context<Self>) {
        self.replace_range(self.selected_range.clone(), "\n", cx);
    }

    fn insert_indent(&mut self, cx: &mut Context<Self>) {
        self.replace_range(self.selected_range.clone(), INDENT_TEXT, cx);
    }

    fn remove_indent(&mut self, cx: &mut Context<Self>) {
        let cursor = self.cursor_offset();
        let lines = collect_line_ranges(self.value.as_ref());
        let line = lines[line_index_for_offset(&lines, cursor)];
        let line_prefix = &self.value[line.start..cursor];
        let removable = if line_prefix.ends_with(INDENT_TEXT) {
            INDENT_TEXT.len()
        } else if line_prefix.ends_with(' ') {
            line_prefix
                .as_bytes()
                .iter()
                .rev()
                .take(INDENT_TEXT.len())
                .take_while(|byte| **byte == b' ')
                .count()
        } else if line_prefix.ends_with('\t') {
            1
        } else {
            0
        };

        if removable == 0 {
            return;
        }

        self.replace_range(cursor - removable..cursor, "", cx);
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        let Some(bounds) = self.last_bounds else {
            return self.value.len();
        };
        if self.last_line_ranges.is_empty() || self.last_line_layouts.is_empty() {
            return self.value.len();
        }

        let local_x = position.x - bounds.left() + self.scroll_offset.x;
        let local_y = position.y - bounds.top() + self.scroll_offset.y;
        let content_y = (local_y - px(VERTICAL_PADDING)).max(px(0.0));
        let line_index =
            ((content_y / self.last_line_height) as usize).min(self.last_line_ranges.len() - 1);
        let x = (local_x - self.text_inset(self.last_gutter_width))
            .max(px(0.0));
        let layout = &self.last_line_layouts[line_index];
        let line = self.last_line_ranges[line_index];
        let local_index = layout
            .closest_index_for_x(x)
            .min(line.end.saturating_sub(line.start));
        line.start + local_index
    }

    fn position_for_offset(&self, offset: usize) -> Option<Point<Pixels>> {
        let bounds = self.last_bounds?;
        let cursor = self.cursor_content_position(offset)?;
        Some(bounds.origin + cursor - self.scroll_offset)
    }

    fn bounds_for_utf8_range(&self, range: &Range<usize>) -> Option<Bounds<Pixels>> {
        let start = self.position_for_offset(range.start)?;
        if range.is_empty() {
            // A newly opened/replaced document may deliberately display its
            // first page while the logical insertion point is further down.
            // Don't give the native IME an off-screen rectangle that would be
            // clamped to an unrelated edge of the launcher. The first edit or
            // composition reveals the real caret and publishes its new bounds.
            let viewport = editor_text_bounds(
                Bounds::new(self.last_bounds?.origin, self.viewport_size),
                self.last_gutter_width,
            );
            let caret = Bounds::new(start, size(px(1.0), self.last_line_height));
            return caret.intersects(&viewport).then(|| caret.intersect(&viewport));
        }
        let end = self.position_for_offset(range.end)?;
        if start.y == end.y {
            return Some(Bounds::from_corners(
                start,
                point(
                    (end.x).max(start.x + px(1.0)),
                    start.y + self.last_line_height,
                ),
            ));
        }

        let bounds = self.last_bounds?;
        Some(Bounds::from_corners(
            start,
            point(
                (bounds.right() - px(HORIZONTAL_PADDING)).max(start.x + px(1.0)),
                end.y + self.last_line_height,
            ),
        ))
    }

    fn handle_key_down(
        &mut self,
        _event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        cx.notify();
    }

    fn action_backspace(&mut self, _: &EditorBackspace, _: &mut Window, cx: &mut Context<Self>) {
        self.backspace(cx);
    }

    fn action_delete(&mut self, _: &EditorDelete, _: &mut Window, cx: &mut Context<Self>) {
        self.delete(cx);
    }

    fn action_left(&mut self, _: &EditorLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_left(false, cx);
    }

    fn action_right(&mut self, _: &EditorRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_right(false, cx);
    }

    fn action_up(&mut self, _: &EditorUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(false, -1, cx);
    }

    fn action_down(&mut self, _: &EditorDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(false, 1, cx);
    }

    fn action_select_left(&mut self, _: &EditorSelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_left(true, cx);
    }

    fn action_select_right(
        &mut self,
        _: &EditorSelectRight,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_right(true, cx);
    }

    fn action_select_up(&mut self, _: &EditorSelectUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(true, -1, cx);
    }

    fn action_select_down(&mut self, _: &EditorSelectDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(true, 1, cx);
    }

    fn action_select_all(&mut self, _: &EditorSelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.update_selection_state(0..self.value.len(), false, cx);
    }

    fn action_home(&mut self, _: &EditorHome, _: &mut Window, cx: &mut Context<Self>) {
        self.move_home(false, false, cx);
    }

    fn action_end(&mut self, _: &EditorEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_end(false, false, cx);
    }

    fn action_enter(&mut self, _: &EditorEnter, _: &mut Window, cx: &mut Context<Self>) {
        self.insert_newline(cx);
    }

    fn action_indent(&mut self, _: &EditorIndent, _: &mut Window, cx: &mut Context<Self>) {
        self.insert_indent(cx);
    }

    fn action_outdent(&mut self, _: &EditorOutdent, _: &mut Window, cx: &mut Context<Self>) {
        self.remove_indent(cx);
    }

    fn action_paste(&mut self, _: &EditorPaste, _: &mut Window, cx: &mut Context<Self>) {
        self.paste_clipboard(cx);
    }

    fn action_cut(&mut self, _: &EditorCut, _: &mut Window, cx: &mut Context<Self>) {
        self.cut_selection(cx);
    }

    fn action_copy(&mut self, _: &EditorCopy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }

    fn action_undo(&mut self, _: &EditorUndo, _: &mut Window, cx: &mut Context<Self>) {
        self.undo(cx);
    }

    fn action_redo(&mut self, _: &EditorRedo, _: &mut Window, cx: &mut Context<Self>) {
        self.redo(cx);
    }

    fn action_save(&mut self, _: &EditorSave, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(CodeEditorEvent::SaveRequested);
    }

    fn action_format(&mut self, _: &EditorFormat, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(CodeEditorEvent::FormatRequested);
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(CodeEditorEvent::PointerInteractionStarted);
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.focus_handle.focus(window, cx);

        if self.start_scrollbar_interaction(event.position, cx) {
            cx.stop_propagation();
            return;
        }
        // Scroll lanes have a margin and a shared corner. These spaces are
        // outside the text viewport; clicking them must not move the caret.
        if self.last_bounds.is_some_and(|bounds| {
            !Bounds::new(bounds.origin, self.viewport_size).contains(&event.position)
        }) {
            cx.emit(CodeEditorEvent::PointerInteractionEnded);
            cx.stop_propagation();
            return;
        }
        self.is_selecting = true;
        if self.toggle_fold_for_mouse_position(event.position, cx) {
            self.is_selecting = false;
            cx.emit(CodeEditorEvent::PointerInteractionEnded);
            cx.stop_propagation();
            return;
        }
        let offset = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(offset, cx);
        } else {
            self.move_to(offset, cx);
        }
        cx.stop_propagation();
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hovered_scrollbar = scrollbar_axis_at_position(
            event.position,
            self.scrollbar_track_bounds(ScrollbarAxis::Vertical),
            self.scrollbar_track_bounds(ScrollbarAxis::Horizontal),
        );
        if self.hovered_scrollbar != hovered_scrollbar {
            self.hovered_scrollbar = hovered_scrollbar;
            cx.notify();
        }
        let hovered_gutter_line = self.last_bounds.filter(|_| self.language != CodeEditorLanguage::PlainText).and_then(|bounds| {
            if !bounds.contains(&event.position)
                || event.position.x
                    >= bounds.left() + self.last_gutter_width
            {
                return None;
            }
            let line_y =
                event.position.y - bounds.top() + self.scroll_offset.y - px(VERTICAL_PADDING);
            (line_y >= px(0.0))
                .then(|| (line_y / self.last_line_height) as usize)
                .filter(|line| *line < self.last_visual_lines.len())
        });
        if self.hovered_gutter_line != hovered_gutter_line {
            self.hovered_gutter_line = hovered_gutter_line;
            cx.notify();
        }
        let release = release_stale_pointer_interaction(
            &mut self.is_selecting,
            &mut self.scrollbar_drag,
            event.pressed_button,
        );
        if release.interaction {
            cx.emit(CodeEditorEvent::PointerInteractionEnded);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.update_scrollbar_drag(event.position, cx) {
            cx.stop_propagation();
            return;
        }
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
        cx.stop_propagation();
    }

    fn handle_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selecting && self.scrollbar_drag.is_none() {
            return;
        }
        self.is_selecting = false;
        if self.scrollbar_drag.take().is_some() {
            cx.notify();
        }
        cx.emit(CodeEditorEvent::PointerInteractionEnded);
    }

    fn handle_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds) = self.last_bounds else {
            return;
        };
        if !bounds.contains(&event.position) {
            return;
        }

        let delta = event.delta.pixel_delta(self.last_line_height);
        let scroll_delta = scroll_offset_delta(delta, event.modifiers.shift);
        // A native gesture can end without moving the viewport. Do not
        // cancel selection or start a scroll transaction for that event.
        if scroll_delta.x == px(0.0) && scroll_delta.y == px(0.0) {
            cx.stop_propagation();
            return;
        }
        if self.is_selecting {
            self.is_selecting = false;
            cx.emit(CodeEditorEvent::PointerInteractionEnded);
        }
        self.scroll_by(scroll_delta, cx);
        cx.stop_propagation();
    }

    fn start_scrollbar_interaction(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(axis) = scrollbar_axis_at_position(
            position,
            self.scrollbar_track_bounds(ScrollbarAxis::Vertical),
            self.scrollbar_track_bounds(ScrollbarAxis::Horizontal),
        ) else {
            return false;
        };
        let Some(thumb) = self.scrollbar_thumb_bounds(axis) else {
            return false;
        };
        // A click beside the thumb pages the viewport, never the text selection.
        if !thumb.contains(&position) {
            match axis {
                ScrollbarAxis::Vertical => {
                    let direction = if position.y < thumb.top() { -1. } else { 1. };
                    self.scroll_offset.y += self.viewport_size.height * direction;
                }
                ScrollbarAxis::Horizontal => {
                    let direction = if position.x < thumb.left() { -1. } else { 1. };
                    let extent = self.viewport_size.width - self.text_inset(self.last_gutter_width);
                    self.scroll_offset.x += extent * direction;
                }
            }
            self.clamp_scroll_offset();
        }
        self.is_selecting = false;
        self.scrollbar_drag = Some(ScrollbarDrag {
            axis,
            pointer_origin: position,
            scroll_origin: self.scroll_offset,
        });
        cx.notify();
        true
    }

    fn update_scrollbar_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.scrollbar_drag else {
            return false;
        };

        let previous = self.scroll_offset;
        match drag.axis {
            ScrollbarAxis::Vertical => {
                let Some(track) = self.scrollbar_track_bounds(ScrollbarAxis::Vertical) else {
                    return true;
                };
                let Some(thumb) = self.scrollbar_thumb_bounds(ScrollbarAxis::Vertical) else {
                    return true;
                };
                let max_scroll = self.max_scroll_offset().y;
                let track_range = (track.size.height - thumb.size.height).max(px(1.0));
                let pointer_delta = position.y - drag.pointer_origin.y;
                self.scroll_offset.y =
                    drag.scroll_origin.y + max_scroll * (pointer_delta / track_range);
            }
            ScrollbarAxis::Horizontal => {
                let Some(track) = self.scrollbar_track_bounds(ScrollbarAxis::Horizontal) else {
                    return true;
                };
                let Some(thumb) = self.scrollbar_thumb_bounds(ScrollbarAxis::Horizontal) else {
                    return true;
                };
                let max_scroll = self.max_scroll_offset().x;
                let track_range = (track.size.width - thumb.size.width).max(px(1.0));
                let pointer_delta = position.x - drag.pointer_origin.x;
                self.scroll_offset.x =
                    drag.scroll_origin.x + max_scroll * (pointer_delta / track_range);
            }
        }
        self.clamp_scroll_offset();
        if self.scroll_offset != previous {
            cx.notify();
        }
        true
    }

    fn scrollbar_track_bounds(&self, axis: ScrollbarAxis) -> Option<Bounds<Pixels>> {
        let bounds = self.last_bounds?;
        let margin = px(SCROLLBAR_MARGIN);
        let lane = px(SCROLLBAR_LANE);
        let max = self.max_scroll_offset();
        let text_left = self.text_inset(self.last_gutter_width);
        match axis {
            ScrollbarAxis::Vertical if max.y > px(0.) => {
                let length = self.viewport_size.height - margin * 2.;
                (length > px(0.) && bounds.size.width >= lane).then(|| Bounds::new(
                    point(bounds.right() - lane, bounds.top() + margin),
                    size(lane, length),
                ))
            }
            ScrollbarAxis::Horizontal if max.x > px(0.) => {
                let length = self.viewport_size.width - text_left - margin;
                (length > px(0.) && bounds.size.height >= lane).then(|| Bounds::new(
                    point(bounds.left() + text_left, bounds.bottom() - lane),
                    size(length, lane),
                ))
            }
            _ => None,
        }
    }

    fn scrollbar_thumb_bounds(&self, axis: ScrollbarAxis) -> Option<Bounds<Pixels>> {
        let track = self.scrollbar_track_bounds(axis)?;
        let max = self.max_scroll_offset();
        Some(match axis {
            ScrollbarAxis::Vertical => {
                let (top, height) = thumb_span(
                    track.size.height, self.viewport_size.height, max.y, self.scroll_offset.y,
                );
                Bounds::new(point(track.left(), track.top() + top), size(track.size.width, height))
            }
            ScrollbarAxis::Horizontal => {
                // Line numbers do not scroll; they are not part of either side of the ratio.
                let (left, width) = thumb_span(
                    track.size.width, self.viewport_size.width - self.text_inset(self.last_gutter_width),
                    max.x, self.scroll_offset.x,
                );
                Bounds::new(point(track.left() + left, track.top()), size(width, track.size.height))
            }
        })
    }

    fn toggle_fold_for_mouse_position(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(bounds) = self.last_bounds else {
            return false;
        };
        let local_y = position.y - bounds.top() + self.scroll_offset.y;
        let content_y = (local_y - px(VERTICAL_PADDING)).max(px(0.0));
        let line_index =
            ((content_y / self.last_line_height) as usize).min(self.last_visual_lines.len());
        let Some(visual_line) = self.last_visual_lines.get(line_index).copied() else {
            return false;
        };
        let line_top =
            bounds.top() + px(VERTICAL_PADDING) + self.last_line_height * line_index as f32
                - self.scroll_offset.y;
        if !visual_line.foldable
            || !fold_marker_bounds(
                bounds,
                self.last_gutter_width,
                line_top,
                self.last_line_height,
            )
            .contains(&position)
        {
            return false;
        }
        let source_line = visual_line.source_line;

        if let Some(index) = self
            .collapsed_lines
            .iter()
            .position(|line| *line == source_line)
        {
            self.collapsed_lines.remove(index);
        } else {
            self.collapsed_lines.push(source_line);
            self.collapsed_lines.sort_unstable();
            self.collapsed_lines.dedup();
        }
        self.invalidate_layout();
        self.clamp_scroll_offset();
        cx.notify();
        true
    }
}

fn release_stale_pointer_interaction(
    is_selecting: &mut bool,
    scrollbar_drag: &mut Option<ScrollbarDrag>,
    pressed_button: Option<MouseButton>,
) -> CodeEditorPointerRelease {
    if pressed_button == Some(MouseButton::Left) || (!*is_selecting && scrollbar_drag.is_none()) {
        return CodeEditorPointerRelease::default();
    }
    *is_selecting = false;
    CodeEditorPointerRelease {
        interaction: true,
        scrollbar_drag: scrollbar_drag.take().is_some(),
    }
}

impl EntityInputHandler for CodeEditorState {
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

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.take().is_some() {
            cx.notify();
        }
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

        let composing = self.marked_range.take().is_some();
        if composing && &self.value[range.clone()] == new_text {
            // The final IME commit can repeat the last preedit verbatim.
            self.move_to(range.end, cx);
        } else {
            self.replace_range_with_history(range, new_text, !composing, cx);
        }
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

        if self.marked_range.is_none() && (!new_text.is_empty() || !range.is_empty()) {
            self.push_undo_snapshot();
        }
        self.value = self.build_replaced_value(&range, new_text);
        self.marked_range =
            (!new_text.is_empty()).then_some(range.start..range.start + new_text.len());
        self.selected_range = composition_selection(range.start, new_text, new_selected_range_utf16);
        self.selection_reversed = false;
        self.preferred_x = None;
        self.cursor_generation = self.cursor_generation.wrapping_add(1);
        self.invalidate_layout();
        self.ensure_cursor_visible();
        cx.emit(CodeEditorEvent::Change);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        self.bounds_for_utf8_range(&range)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.offset_to_utf16(self.index_for_mouse_position(point)))
    }
}

impl Focusable for CodeEditorState {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

struct EditorElement {
    placeholder: SharedString,
    editor: Entity<CodeEditorState>,
    colors: ThemeColors,
}

struct PrepaintState {
    current_line: Option<PaintQuad>,
    cursor: Option<PaintQuad>,
    cursor_generation: u64,
    selection: Vec<PaintQuad>,
    diagnostics: Vec<PaintQuad>,
    gutter_background: Option<PaintQuad>,
    divider: Option<PaintQuad>,
    placeholder: Option<ShapedLine>,
    gutter_width: Pixels,
    line_height: Pixels,
    line_ranges: Arc<Vec<LineRange>>,
    visual_lines: Arc<Vec<VisualLine>>,
    line_layouts: Arc<Vec<Arc<LineLayout>>>,
    diagnostic_ranges: Arc<Vec<DiagnosticRange>>,
    highlights: Arc<Vec<HighlightRange>>,
    visible_decorations: Vec<DecorationRun>,
    visible_decoration_ranges: Vec<Range<usize>>,
    line_numbers: Vec<(usize, ShapedLine)>,
    fold_markers: Vec<(usize, ShapedLine)>,
    visible_lines: Range<usize>,
    layout_revision: u64,
    layout_language: CodeEditorLanguage,
    layout_colors: ThemeColors,
    layout_font: Font,
    layout_font_size: Pixels,
    content_width: Pixels,
}

struct EditorLayoutSnapshot {
    highlights: Arc<Vec<HighlightRange>>,
    line_ranges: Arc<Vec<LineRange>>,
    visual_lines: Arc<Vec<VisualLine>>,
    line_layouts: Arc<Vec<Arc<LineLayout>>>,
    diagnostic_ranges: Arc<Vec<DiagnosticRange>>,
    gutter_width: Pixels,
    line_height: Pixels,
    content_width: Pixels,
    content_height: Pixels,
}

impl Default for EditorLayoutSnapshot {
    fn default() -> Self {
        Self {
            highlights: Arc::new(Vec::new()),
            line_ranges: Arc::new(Vec::new()),
            visual_lines: Arc::new(Vec::new()),
            line_layouts: Arc::new(Vec::new()),
            diagnostic_ranges: Arc::new(Vec::new()),
            gutter_width: px(0.0),
            line_height: px(0.0),
            content_width: px(0.0),
            content_height: px(0.0),
        }
    }
}

impl IntoElement for EditorElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EditorElement {
    type RequestLayoutState = EditorLayoutSnapshot;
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
        let editor = self.editor.read(cx);
        let layout_snapshot = build_layout_snapshot(&editor, &self.colors, window);

        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        style.min_size.width = px(0.0).into();
        style.min_size.height = px(0.0).into();
        (window.request_layout(style, [], cx), layout_snapshot)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::diagnostics::inspector::InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let layout_snapshot = std::mem::replace(request_layout, EditorLayoutSnapshot::default());
        let line_ranges = layout_snapshot.line_ranges;
        let visual_lines = layout_snapshot.visual_lines;
        let line_layouts = layout_snapshot.line_layouts;
        let gutter_width = layout_snapshot.gutter_width;
        let line_height = layout_snapshot.line_height;
        self.editor.update(cx, |editor, _cx| {
            editor.content_size = size(
                layout_snapshot.content_width,
                layout_snapshot.content_height,
            );
            editor.viewport_size = editor_viewport(bounds.size, editor.content_size);
            editor.last_bounds = Some(bounds);
            editor.last_gutter_width = gutter_width;
            editor.clamp_scroll_offset();
            if editor.pending_cursor_reveal {
                editor.pending_cursor_reveal = false;
                let offset = editor.cursor_offset();
                let index = line_index_for_offset(&line_ranges, offset);
                if let Some((line, layout)) = line_ranges.get(index).zip(line_layouts.get(index)) {
                    let local = offset.saturating_sub(line.start).min(line.end - line.start);
                    let position = point(
                        editor.text_inset(gutter_width) + layout.x_for_index(local),
                        px(VERTICAL_PADDING) + line_height * index as f32,
                    );
                    editor.reveal_cursor_position(position, gutter_width, line_height);
                }
            }
        });
        let editor = self.editor.read(cx);
        let visible_lines = visible_line_range(
            editor.scroll_offset.y,
            editor.viewport_size.height,
            line_height,
            line_ranges.len(),
        );
        let diagnostic_ranges = layout_snapshot.diagnostic_ranges;
        let highlights = layout_snapshot.highlights;
        let scroll_offset = editor.scroll_offset;
        let plain = editor.language == CodeEditorLanguage::PlainText;
        let content_x = bounds.left() + editor.text_inset(gutter_width) - scroll_offset.x;
        let content_y = bounds.top() + px(VERTICAL_PADDING) - scroll_offset.y;

        let gutter_background = (!plain).then(|| fill(
            Bounds::new(bounds.origin, size(gutter_width, editor.viewport_size.height)),
            self.colors.surface.alpha(0.70),
        ));
        let divider = (!plain).then(|| fill(
            Bounds::new(
                point(bounds.left() + gutter_width - px(1.), bounds.top()),
                size(px(1.), editor.viewport_size.height),
            ),
            self.colors.border,
        ));

        let mut visible_decorations = Vec::new();
        let mut visible_decoration_ranges = Vec::with_capacity(visible_lines.len());
        // The document retains only native layout geometry. Decorations
        // are constructed for the current materialization range.
        let mut line_numbers = Vec::with_capacity(visible_lines.len());
        let mut fold_markers = Vec::new();
        let mut selection = Vec::new();
        let mut diagnostics = Vec::new();
        let cursor_line = line_index_for_offset(&line_ranges, editor.cursor_offset());
        let selection_range = editor.selected_range.clone();
        let cursor_visible = editor.focus_handle.is_focused(window);


        for index in visible_lines.clone() {
            let line = line_ranges[index];
            let visual_line = visual_lines[index];
            let layout = &line_layouts[index];
            let line_highlights = tokens_on_line(&highlights, line);
            let len = line.end - line.start + if visual_line.folded { "  ...".len() } else { 0 };
            let start = visible_decorations.len();
            append_line_decorations(len, line.start, editor.marked_range.as_ref(),
                line_highlights, text_style.color, &mut visible_decorations);
            visible_decoration_ranges.push(start..visible_decorations.len());
            if !selection_range.is_empty() {
                let overlap_start = selection_range.start.max(line.start);
                let overlap_end = selection_range.end.min(line.end);
                if overlap_start < overlap_end {
                    let start_x = layout.x_for_index(overlap_start - line.start);
                    let end_x = layout.x_for_index(overlap_end - line.start);
                    selection.push(fill(
                        Bounds::new(
                            point(content_x + start_x, content_y + line_height * index as f32),
                            size((end_x - start_x).max(px(1.0)), line_height),
                        ),
                        self.colors.accent.alpha(if self.colors.bg.l < 0.5 { 0.30 } else { 0.17 }),
                    ));
                }
            }

            for diagnostic in diagnostic_ranges.iter() {
                let overlap_start = diagnostic.start.max(line.start);
                let overlap_end = diagnostic.end.min(line.end);
                if overlap_start >= overlap_end {
                    continue;
                }

                let start_x = layout.x_for_index(overlap_start - line.start);
                let end_x = layout.x_for_index(
                    overlap_end
                        .saturating_sub(line.start)
                        .min(line.end.saturating_sub(line.start)),
                );
                diagnostics.push(fill(
                    Bounds::new(
                        point(
                            content_x + start_x,
                            content_y + line_height * index as f32 + line_height - px(2.5),
                        ),
                        size((end_x - start_x).max(px(2.0)), px(2.0)),
                    ),
                    diagnostic.color,
                ));
            }

            if !plain {
                let text = SharedString::from((visual_line.source_line + 1).to_string());
                let color = if cursor_visible && index == cursor_line {
                    self.colors.text_primary
                } else {
                    self.colors.text_secondary
                };
                let run = editor_text_run(text.len(), text_style.font(), color);
                line_numbers.push((
                    index,
                    window.text_system().shape_line(text, px(NUMBER_FONT_SIZE), &[run], None),
                ));
            }
            if visual_line.foldable
                && (editor.hovered_gutter_line == Some(index) || visual_line.folded)
            {
                let marker = if visual_line.folded { "▸" } else { "⌄" };
                fold_markers.push((
                    index,
                    window.text_system().shape_line(
                        SharedString::from(marker),
                        font_size,
                        &[TextRun {
                            len: marker.len(),
                            font: text_style.font(),
                            color: if visual_line.folded {
                                self.colors.accent
                            } else {
                                self.colors.text_muted
                            },
                            background_color: None,
                            background_corner_radius: None,
                            background_padding: None,
                            underline: None,
                            strikethrough: None,
                        }],
                        None,
                    ),
                ));
            }
        }

        let current_line = (!plain && cursor_visible && selection_range.is_empty()
            && visible_lines.contains(&cursor_line)).then(|| fill(
            Bounds::new(
                point(bounds.left(), content_y + line_height * cursor_line as f32),
                size(bounds.size.width, line_height),
            ),
            self.colors.accent.alpha(if self.colors.bg.l < 0.5 { 0.09 } else { 0.05 }),
        ));

        let cursor = if editor.selected_range.is_empty() && cursor_visible && visible_lines.contains(&cursor_line) {
            line_layouts.get(cursor_line).zip(line_ranges.get(cursor_line))
                .map(|(layout, line)| {
                    let local = editor.cursor_offset().saturating_sub(line.start).min(line.end - line.start);
                    let position = point(content_x + layout.x_for_index(local),
                        content_y + line_height * cursor_line as f32);
                    fill(
                        Bounds::new(position, size(px(1.5), line_height)),
                        if self.colors.bg.l < 0.5 {
                            hsla(0.0, 0.0, 1.0, 0.92)
                        } else {
                            black()
                        },
                    )
                })
        } else {
            None
        };

        let placeholder = (editor.value.is_empty() && !self.placeholder.is_empty()).then(|| {
            window.text_system().shape_line(
                self.placeholder.clone(), font_size,
                &[TextRun {
                    len: self.placeholder.len(),
                    font: text_style.font(),
                    color: self.colors.text_muted,
                    background_color: None,
                    background_corner_radius: None,
                    background_padding: None,
                    underline: None,
                    strikethrough: None,
                }], None,
            )
        });
        PrepaintState {
            placeholder,
            current_line,
            cursor,
            cursor_generation: editor.cursor_generation,
            selection,
            diagnostics,
            gutter_background,
            divider,
            gutter_width,
            line_height,
            line_ranges,
            visual_lines,
            line_layouts,
            diagnostic_ranges,
            highlights,
            visible_decorations,
            visible_decoration_ranges,
            line_numbers,
            fold_markers,
            visible_lines,
            layout_revision: editor.layout_revision,
            layout_language: resolved_language(editor.value.as_ref(), editor.language),
            layout_colors: self.colors,
            layout_font: text_style.font(),
            layout_font_size: font_size,
            content_width: layout_snapshot.content_width,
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
        let focus_handle = self.editor.read(cx).focus_handle.clone();
        window.set_input_handler(
            &focus_handle,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );

        if let Some(gutter_background) = prepaint.gutter_background.take() {
            window.paint_quad(gutter_background);
        }
        if let Some(divider) = prepaint.divider.take() {
            window.paint_quad(divider);
        }

        let editor = self.editor.read(cx);
        let plain = editor.language == CodeEditorLanguage::PlainText;
        let content_x = bounds.left() + editor.text_inset(prepaint.gutter_width)
            - editor.scroll_offset.x;
        let scroll_y = self.editor.read(cx).scroll_offset.y;
        let content_y = bounds.top() + px(VERTICAL_PADDING) - scroll_y;
        let number_x = line_number_right(bounds, prepaint.gutter_width);

        let viewport = Bounds::new(bounds.origin, editor.viewport_size);
        let text_bounds = if plain { viewport } else { editor_text_bounds(viewport, prepaint.gutter_width) };
        let translation = editor.caret_motion.apply(
            &mut prepaint.cursor,
            text_bounds,
            prepaint.cursor_generation,
            window,
        );
        window.with_content_mask(Some(ContentMask::new(viewport)), |window| {
            for (index, number) in &prepaint.line_numbers {
                let origin_y = content_y + prepaint.line_height * *index as f32;
                let line = &prepaint.line_layouts[*index];
                // Both runs are vertically centered by GPUI. Shift the smaller
                // number by the baseline difference before device-pixel snapping.
                let baseline_delta = if line.len == 0 {
                    px(0.)
                } else {
                    (line.ascent - line.descent - number.ascent + number.descent) * 0.5
                };
                let _ = number.paint(
                    point(number_x - number.width, origin_y + baseline_delta),
                    prepaint.line_height,
                    window,
                    cx,
                );
            }
            for (index, marker) in &prepaint.fold_markers {
                let marker_bounds = fold_marker_bounds(
                    bounds,
                    prepaint.gutter_width,
                    content_y + prepaint.line_height * *index as f32,
                    prepaint.line_height,
                );
                let _ = marker.paint(
                    point(marker_bounds.left() + (marker_bounds.size.width - marker.width) * 0.5, marker_bounds.top()),
                    prepaint.line_height,
                    window,
                    cx,
                );
            }
        });
        window.with_content_mask(Some(ContentMask::new(text_bounds)), |window| {
            if let Some(current_line) = prepaint.current_line.take() {
                window.paint_quad(current_line);
            }

            for quad in prepaint.selection.drain(..) {
                window.paint_quad(quad);
            }

            for quad in prepaint.diagnostics.drain(..) {
                window.paint_quad(quad);
            }

            for (index, decorations) in prepaint.visible_lines.clone().zip(&prepaint.visible_decoration_ranges) {
                let origin_y = content_y + prepaint.line_height * index as f32;
                let layout = &prepaint.line_layouts[index];
                let _ = layout.paint(point(content_x, origin_y), prepaint.line_height,
                    TextAlign::default(), None, &prepaint.visible_decorations[decorations.clone()], window, cx);
            }

            if let Some(placeholder) = prepaint.placeholder.take() {
                let _ = placeholder.paint(point(content_x, content_y), prepaint.line_height, window, cx);
            }
            if let Some(cursor) = prepaint.cursor.take() {
                window.with_global_id(ElementId::View(self.editor.entity_id()), |_, window| {
                    window.paint_blinking_quad_with_translation(
                        ("editor-caret", prepaint.cursor_generation),
                        cursor, CURSOR_BLINK_HALF_PERIOD, translation,
                    );
                });
            }
        });

        self.paint_scrollbars(bounds, window, cx);

        self.editor.update(cx, |editor, _cx| {
            editor.last_bounds = Some(bounds);
            editor.last_line_ranges = prepaint.line_ranges.clone();
            editor.last_visual_lines = prepaint.visual_lines.clone();
            editor.last_line_layouts = prepaint.line_layouts.clone();
            editor.last_diagnostic_ranges = prepaint.diagnostic_ranges.clone();
            editor.last_highlights = prepaint.highlights.clone();
            editor.last_layout_revision = prepaint.layout_revision;
            editor.last_layout_value = editor.value.clone();
            editor.last_layout_language = prepaint.layout_language;
            editor.last_layout_colors = Some(prepaint.layout_colors);
            editor.last_layout_font = Some(prepaint.layout_font.clone());
            editor.last_layout_font_size = prepaint.layout_font_size;
            editor.last_content_width = prepaint.content_width;
            editor.last_line_height = prepaint.line_height;
            editor.last_gutter_width = prepaint.gutter_width;
        });
    }
}

impl EditorElement {
    fn paint_scrollbars(&self, _bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let editor = self.editor.read(cx);
        for axis in [ScrollbarAxis::Vertical, ScrollbarAxis::Horizontal] {
            let Some(hitbox) = editor.scrollbar_thumb_bounds(axis) else {
                continue;
            };
            let dragging = editor.scrollbar_drag.is_some_and(|drag| drag.axis == axis);
            let hovered = editor.hovered_scrollbar == Some(axis);
            let (thickness, opacity) = if dragging {
                (7., 0.56)
            } else if hovered {
                (6., 0.42)
            } else {
                (4., 0.24)
            };
            let inset = px((SCROLLBAR_LANE - thickness) * 0.5);
            let thumb = match axis {
                ScrollbarAxis::Vertical => Bounds::new(
                    point(hitbox.left() + inset, hitbox.top()),
                    size(px(thickness), hitbox.size.height),
                ),
                ScrollbarAxis::Horizontal => Bounds::new(
                    point(hitbox.left(), hitbox.top() + inset),
                    size(hitbox.size.width, px(thickness)),
                ),
            };
            window.paint_quad(
                fill(thumb, self.colors.text_primary.alpha(opacity)).corner_radii(px(thickness * 0.5)),
            );
        }
    }
}

#[derive(IntoElement)]
pub struct CodeEditor {
    placeholder: SharedString,
    state: Entity<CodeEditorState>,
    colors: ThemeColors,
    base: gpui::Div,
}

impl CodeEditor {
    pub fn new(state: &Entity<CodeEditorState>, colors: &ThemeColors) -> Self {
        Self {
            placeholder: SharedString::default(),
            state: state.clone(),
            colors: *colors,
            base: div(),
        }
    }
}

impl CodeEditor {
    pub fn placeholder(mut self, value: impl Into<SharedString>) -> Self {
        self.placeholder = value.into();
        self
    }
}

impl Styled for CodeEditor {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.base.style()
    }
}

impl gpui::RenderOnce for CodeEditor {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus_handle = self.state.read(cx).focus_handle.clone();
        let state_for_key = self.state.clone();
        let state_for_mouse_down = self.state.clone();
        let state_for_mouse_move = self.state.clone();
        let state_for_mouse_up = self.state.clone();
        let state_for_mouse_up_out = self.state.clone();
        let state_for_scroll = self.state.clone();
        let state_for_hover = self.state.clone();

        let plain = self.state.read(cx).language == CodeEditorLanguage::PlainText;
        let base = if plain {
            // PlainText is also used by the CurseForge share dialog; keep its field style.
            self.base
        } else {
            let family = self.state.read(cx).code_typeface.borrow_mut()
                .resolve(cx.text_system().font_names());
            self.base
                .font_family(family)
                .text_size(px(CODE_FONT_SIZE))
                .line_height(px(CODE_LINE_HEIGHT))
                .text_color(self.colors.text_primary)
                .bg(self.colors.paper)
        };
        base.id(("code-editor", self.state.entity_id()))
            .key_context("CodeEditor")
            .track_focus(&focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_hover(move |hovered, _window, cx| {
                if !*hovered {
                    state_for_hover.update(cx, |editor, cx| {
                        if editor.hovered_gutter_line.is_some() || editor.hovered_scrollbar.is_some() {
                            editor.hovered_gutter_line = None;
                            editor.hovered_scrollbar = None;
                            cx.notify();
                        }
                    });
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorBackspace, _window, cx| {
                    state.update(cx, |editor, cx| editor.backspace(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorDelete, _window, cx| {
                    state.update(cx, |editor, cx| editor.delete(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorLeft, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_left(false, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorRight, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_right(false, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorUp, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_vertical(false, -1, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorDown, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_vertical(false, 1, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorSelectLeft, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_left(true, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorSelectRight, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_right(true, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorSelectUp, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_vertical(true, -1, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorSelectDown, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_vertical(true, 1, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorSelectAll, _window, cx| {
                    state.update(cx, |editor, cx| {
                        editor.update_selection_state(0..editor.value.len(), false, cx);
                    });
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorHome, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_home(false, false, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorEnd, _window, cx| {
                    state.update(cx, |editor, cx| editor.move_end(false, false, cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorEnter, _window, cx| {
                    state.update(cx, |editor, cx| editor.insert_newline(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorIndent, window, cx| {
                    if plain { window.focus_next(cx); } else { state.update(cx, |editor, cx| editor.insert_indent(cx)); }
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorOutdent, window, cx| {
                    if plain { window.focus_prev(cx); } else { state.update(cx, |editor, cx| editor.remove_indent(cx)); }
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorPaste, _window, cx| {
                    state.update(cx, |editor, cx| editor.paste_clipboard(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorCut, _window, cx| {
                    state.update(cx, |editor, cx| editor.cut_selection(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorCopy, _window, cx| {
                    state.update(cx, |editor, cx| editor.copy_selection(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorUndo, _window, cx| {
                    state.update(cx, |editor, cx| editor.undo(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorRedo, _window, cx| {
                    state.update(cx, |editor, cx| editor.redo(cx));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorSave, _window, cx| {
                    state.update(cx, |_editor, cx| cx.emit(CodeEditorEvent::SaveRequested));
                }
            })
            .on_action({
                let state = self.state.clone();
                move |_: &EditorFormat, _window, cx| {
                    state.update(cx, |_editor, cx| cx.emit(CodeEditorEvent::FormatRequested));
                }
            })
            .on_key_down(move |event, window, cx| {
                state_for_key.update(cx, |editor, cx| {
                    editor.handle_key_down(event, window, cx);
                });
            })
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                state_for_mouse_down.update(cx, |editor, cx| {
                    editor.handle_mouse_down(event, window, cx);
                });
            })
            .on_mouse_move(move |event, window, cx| {
                state_for_mouse_move.update(cx, |editor, cx| {
                    editor.handle_mouse_move(event, window, cx);
                });
            })
            .on_mouse_up(MouseButton::Left, move |event, window, cx| {
                state_for_mouse_up.update(cx, |editor, cx| {
                    editor.handle_mouse_up(event, window, cx);
                });
            })
            .on_mouse_up_out(MouseButton::Left, move |event, window, cx| {
                state_for_mouse_up_out.update(cx, |editor, cx| {
                    editor.handle_mouse_up(event, window, cx);
                });
            })
            .on_scroll_wheel(move |event, window, cx| {
                state_for_scroll.update(cx, |editor, cx| {
                    editor.handle_scroll_wheel(event, window, cx);
                });
            })
            .overflow_hidden()
            .child(EditorElement {
                placeholder: self.placeholder,
                editor: self.state,
                colors: self.colors,
            })
    }
}

// GPUI shares its catalog until deferred system-font discovery publishes
// another snapshot. Resolve once per snapshot rather than once per frame.
#[derive(Default)]
struct CodeTypeface {
    catalog: Option<Arc<[String]>>,
    family: &'static str,
}

impl CodeTypeface {
    fn resolve(&mut self, available: Arc<[String]>) -> &'static str {
        if !self.catalog.as_ref().is_some_and(|old| Arc::ptr_eq(old, &available)) {
            self.family = code_font_family(&available);
            self.catalog = Some(available);
        }
        self.family
    }
}

fn code_font_family(available: &[String]) -> &'static str {
    ["Cascadia Mono", "Consolas", "Menlo", "DejaVu Sans Mono", "Liberation Mono", "Droid Sans Mono"]
        .into_iter()
        .find(|candidate| available.iter().any(|name| name.eq_ignore_ascii_case(candidate)))
        .unwrap_or("monospace")
}

fn editor_text_run(len: usize, font: Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font,
        color,
        background_color: None,
        background_corner_radius: None,
        background_padding: None,
        underline: None,
        strikethrough: None,
    }
}

// Measure the same digit and font size used by the line-number painter.
// Folding must not shrink the gutter, so count source lines, not visual lines.
fn measured_gutter_width(source_lines: usize, digit_advance: Pixels) -> Pixels {
    let digits = (source_lines.max(1).ilog10() + 1).max(2);
    px(NUMBER_PADDING + FOLD_NUMBER_GAP + FOLD_MARKER_WIDTH)
        + (digit_advance * digits as f32).ceil()
}

fn build_layout_snapshot(
    editor: &CodeEditorState,
    colors: &ThemeColors,
    window: &mut Window,
) -> EditorLayoutSnapshot {
    let text_style = window.text_style();
    let line_height = text_style.line_height_in_pixels(window.rem_size());
    let font_size = text_style.font_size.to_pixels(window.rem_size());
    let font = text_style.font();
    if editor.last_layout_revision == editor.layout_revision
        && editor.last_layout_colors == Some(*colors)
        && editor.last_layout_font.as_ref() == Some(&font)
        && editor.last_layout_font_size == font_size
        && !editor.last_line_ranges.is_empty()
        && editor.last_line_ranges.len() == editor.last_visual_lines.len()
        && editor.last_line_ranges.len() == editor.last_line_layouts.len()
    {
        let line_count = editor.last_line_ranges.len().max(1);
        return EditorLayoutSnapshot {
            line_ranges: editor.last_line_ranges.clone(),
            visual_lines: editor.last_visual_lines.clone(),
            line_layouts: editor.last_line_layouts.clone(),
            diagnostic_ranges: editor.last_diagnostic_ranges.clone(),
            highlights: editor.last_highlights.clone(),
            gutter_width: editor.last_gutter_width,
            line_height,
            content_width: editor.last_content_width,
            content_height: line_height * line_count as f32 + px(VERTICAL_PADDING * 2.0),
        };
    }
    let all_line_ranges = collect_line_ranges(editor.value.as_ref());
    let plain = editor.language == CodeEditorLanguage::PlainText;
    let fold_regions = if plain { Vec::new() } else {
        collect_fold_regions(editor.value.as_ref(), &all_line_ranges, editor.language)
    };
    let visual_lines =
        collect_visual_lines(&all_line_ranges, &fold_regions, &editor.collapsed_lines);
    let line_ranges = visual_lines
        .iter()
        .map(|line| line.range)
        .collect::<Vec<_>>();
    let line_count = line_ranges.len().max(1);
    let gutter_width = if plain {
        px(0.)
    } else {
        let run = editor_text_run(1, font.clone(), colors.text_secondary);
        let digit = window.text_system().layout_line(
            &SharedString::from("0"), px(NUMBER_FONT_SIZE), &[run], None,
        );
        measured_gutter_width(all_line_ranges.len(), digit.width)
    };
    let palette = syntax_palette(colors);
    let language = resolved_language(editor.value.as_ref(), editor.language);
    let reuse_syntax = editor.last_layout_colors == Some(*colors)
        && editor.last_layout_language == language;
    let same_text = reuse_syntax && editor.last_layout_value == editor.value;
    let highlights = if plain { Arc::new(Vec::new()) } else if same_text {
        editor.last_highlights.clone()
    } else if reuse_syntax {
        Arc::new(incremental_highlights(
            editor.last_layout_value.as_ref(), editor.value.as_ref(),
            &editor.last_highlights, language, &palette,
        ))
    } else {
        Arc::new(code_highlights(editor.value.as_ref(), language, &palette))
    };
    let diagnostic_ranges = if plain { Arc::new(Vec::new()) } else if same_text {
        editor.last_diagnostic_ranges.clone()
    } else {
        Arc::new(format_diagnostics(editor.value.as_ref(), language, &palette))
    };
    // Geometry is independent of syntax colors and IME decoration.
    // Match exact visual-line bytes and fold suffixes at both ends; this
    // also handles line insertion/removal without storing a second map.
    let reusable = editor.last_layout_font.as_ref() == Some(&font)
        && editor.last_layout_font_size == font_size
        && editor.last_visual_lines.len() == editor.last_line_layouts.len();
    let (prefix, suffix) = if reusable {
        matching_visual_line_ends(editor.last_layout_value.as_ref(), &editor.last_visual_lines,
            editor.value.as_ref(), &visual_lines)
    } else { (0, 0) };
    let old_count = editor.last_line_layouts.len();
    let new_count = visual_lines.len();
    let line_layouts = line_ranges.iter().zip(&visual_lines).enumerate().map(|(index, (&line, visual_line))| {
        if index < prefix {
            return Arc::clone(&editor.last_line_layouts[index]);
        }
        if index >= new_count - suffix {
            return Arc::clone(&editor.last_line_layouts[old_count - (new_count - index)]);
        }
        let text = editor_line_text(editor.value.as_ref(), line, visual_line.folded);
        // Syntax and IME runs use the same font, and GPUI coalesces
        // adjacent equal font IDs. Exact geometry does not need decorations.
        let run = editor_text_run(text.len(), font.clone(), text_style.color);
        window.text_system().layout_line(&text, font_size, &[run], None)
    }).collect::<Vec<_>>();
    let widest_line_width = line_layouts
        .iter()
        .map(|layout| layout.width)
        .max()
        .unwrap_or(px(0.0));

    EditorLayoutSnapshot {
        line_ranges: Arc::new(line_ranges),
        visual_lines: Arc::new(visual_lines),
        line_layouts: Arc::new(line_layouts),
        diagnostic_ranges,
        highlights,
        gutter_width,
        line_height,
        content_width: widest_line_width + editor.text_inset(gutter_width)
            + if plain { px(11.) } else { px(HORIZONTAL_PADDING) },
        content_height: line_height * line_count as f32 + px(VERTICAL_PADDING * 2.0),
    }
}

fn matching_visual_line_ends(
    old_text: &str, old: &[VisualLine], new_text: &str, new: &[VisualLine],
) -> (usize, usize) {
    let equal = |a: &VisualLine, b: &VisualLine| {
        a.folded == b.folded
            && old_text.get(a.range.start..a.range.end)
                .zip(new_text.get(b.range.start..b.range.end))
                .is_some_and(|(a, b)| a == b)
    };
    let prefix = old.iter().zip(new).take_while(|(a, b)| equal(a, b)).count();
    let suffix = old[prefix..].iter().rev().zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| equal(a, b)).count();
    (prefix, suffix)
}

fn editor_line_text(text: &str, line: LineRange, folded: bool) -> SharedString {
    let mut text = text[line.start..line.end].to_string();
    if folded {
        text.push_str("  ...");
    }
    SharedString::from(text)
}

fn collect_line_ranges(text: &str) -> Vec<LineRange> {
    let mut line_ranges = Vec::new();
    let mut start = 0;
    for (index, character) in text.char_indices() {
        if character == '\n' {
            line_ranges.push(LineRange { start, end: index });
            start = index + character.len_utf8();
        }
    }
    line_ranges.push(LineRange {
        start,
        end: text.len(),
    });
    line_ranges
}

fn line_index_for_offset(line_ranges: &[LineRange], offset: usize) -> usize {
    if line_ranges.is_empty() {
        return 0;
    }
    line_ranges
        .partition_point(|line| line.start <= offset)
        .saturating_sub(1)
        .min(line_ranges.len().saturating_sub(1))
}

fn grapheme_column(text: &str, line_start: usize, offset: usize) -> usize {
    text[line_start..offset].graphemes(true).count()
}

fn offset_for_grapheme_column(
    text: &str,
    line_start: usize,
    line_end: usize,
    column: usize,
) -> usize {
    let line_text = &text[line_start..line_end];
    let mut graphemes = line_text.grapheme_indices(true);
    for _ in 0..column {
        let Some((index, _)) = graphemes.next() else {
            return line_end;
        };
        if index == line_text.len() {
            return line_end;
        }
    }
    match graphemes.next() {
        Some((index, _)) => line_start + index,
        None => line_end,
    }
}

// A vertical lane can cause horizontal overflow and vice versa. Solve both
// axes together, independent of hover state, to avoid resizing on pointer entry.
fn editor_viewport(bounds: Size<Pixels>, content: Size<Pixels>) -> Size<Pixels> {
    let lane = px(SCROLLBAR_LANE);
    let vertical = content.height > bounds.height;
    let horizontal = content.width > bounds.width - if vertical { lane } else { px(0.) };
    let height = if horizontal { (bounds.height - lane).max(px(0.)) } else { bounds.height };
    let width = if content.height > height { (bounds.width - lane).max(px(0.)) } else { bounds.width };
    size(width, height)
}

fn thumb_span(track: Pixels, viewport: Pixels, max_scroll: Pixels, scroll: Pixels) -> (Pixels, Pixels) {
    if max_scroll <= px(0.) || track <= px(0.) {
        return (px(0.), track.max(px(0.)));
    }
    let ratio = viewport / (viewport + max_scroll);
    let length = (track * ratio).max(px(SCROLLBAR_MIN_THUMB).min(track * 0.5)).min(track);
    let origin = (track - length) * (scroll / max_scroll).clamp(0., 1.);
    (origin, length)
}

fn clamp_scroll_offset(
    offset: Point<Pixels>,
    content_size: Size<Pixels>,
    viewport_size: Size<Pixels>,
) -> Point<Pixels> {
    let max_x = (content_size.width - viewport_size.width).max(px(0.0));
    let max_y = (content_size.height - viewport_size.height).max(px(0.0));
    point(
        offset.x.min(max_x).max(px(0.0)),
        offset.y.min(max_y).max(px(0.0)),
    )
}

fn reveal_cursor_left(cursor_x: Pixels, scroll_x: Pixels, text_left: Pixels) -> Pixels {
    if cursor_x < scroll_x + text_left {
        (cursor_x - text_left).max(px(0.0))
    } else {
        scroll_x
    }
}

fn editor_text_bounds(bounds: Bounds<Pixels>, gutter_width: Pixels) -> Bounds<Pixels> {
    let left = (bounds.left() + gutter_width).min(bounds.right());
    Bounds::new(
        point(left, bounds.top()),
        size((bounds.right() - left).max(px(0.0)), bounds.size.height),
    )
}

fn fold_marker_bounds(
    bounds: Bounds<Pixels>,
    gutter_width: Pixels,
    line_top: Pixels,
    line_height: Pixels,
) -> Bounds<Pixels> {
    Bounds::new(
        point(
            bounds.left() + gutter_width - px(FOLD_MARKER_WIDTH),
            line_top,
        ),
        size(px(FOLD_MARKER_WIDTH), line_height),
    )
}

fn line_number_right(bounds: Bounds<Pixels>, gutter_width: Pixels) -> Pixels {
    bounds.left() + gutter_width - px(FOLD_MARKER_WIDTH + FOLD_NUMBER_GAP)
}

fn visible_line_range(
    scroll_y: Pixels,
    viewport_height: Pixels,
    line_height: Pixels,
    line_count: usize,
) -> Range<usize> {
    if line_count == 0 || line_height <= px(0.0) || viewport_height <= px(0.0) {
        return 0..0;
    }
    const OVERSCAN_LINES: usize = 2;
    let content_y = (scroll_y - px(VERTICAL_PADDING)).max(px(0.0));
    let first = (content_y / line_height) as usize;
    let visible_count = (viewport_height / line_height) as usize + 1;
    first.saturating_sub(OVERSCAN_LINES)
        ..first
            .saturating_add(visible_count)
            .saturating_add(OVERSCAN_LINES)
            .min(line_count)
}

fn scroll_offset_delta(delta: Point<Pixels>, shift: bool) -> Point<Pixels> {
    if shift && delta.x == px(0.0) {
        return point(px(0.0) - delta.y, px(0.0));
    }

    point(px(0.0) - delta.x, px(0.0) - delta.y)
}

fn scrollbar_axis_at_position(
    position: Point<Pixels>,
    vertical_thumb: Option<Bounds<Pixels>>,
    horizontal_thumb: Option<Bounds<Pixels>>,
) -> Option<ScrollbarAxis> {
    if vertical_thumb.is_some_and(|bounds| bounds.contains(&position)) {
        return Some(ScrollbarAxis::Vertical);
    }
    if horizontal_thumb.is_some_and(|bounds| bounds.contains(&position)) {
        return Some(ScrollbarAxis::Horizontal);
    }
    None
}

fn collect_visual_lines(
    line_ranges: &[LineRange],
    fold_regions: &[FoldRegion],
    collapsed_lines: &[usize],
) -> Vec<VisualLine> {
    let mut visual_lines = Vec::with_capacity(line_ranges.len());
    let mut index = 0;
    let mut region_index = 0;
    while index < line_ranges.len() {
        while fold_regions
            .get(region_index)
            .is_some_and(|region| region.start_line < index)
        {
            region_index += 1;
        }
        let region = fold_regions
            .get(region_index)
            .filter(|region| region.start_line == index);
        let folded_region = region.filter(|_| collapsed_lines.binary_search(&index).is_ok());
        visual_lines.push(VisualLine {
            range: line_ranges[index],
            source_line: index,
            foldable: region.is_some(),
            folded: folded_region.is_some(),
        });
        if let Some(region) = folded_region {
            index = region.end_line.saturating_add(1);
        } else {
            index += 1;
        }
    }
    visual_lines
}

fn collect_fold_regions(
    text: &str,
    line_ranges: &[LineRange],
    language: CodeEditorLanguage,
) -> Vec<FoldRegion> {
    let mut stack: Vec<(char, usize)> = Vec::new();
    let mut regions = Vec::new();
    let generic = resolved_language(text, language) == CodeEditorLanguage::GenericCode;
    let mut offset = 0;
    while offset < text.len() {
        if generic && text[offset..].starts_with("//") {
            offset = text[offset..]
                .find('\n')
                .map_or(text.len(), |end| offset + end);
            continue;
        }
        if generic && text[offset..].starts_with("/*") {
            offset = text[offset + 2..]
                .find("*/")
                .map_or(text.len(), |end| offset + end + 4);
            continue;
        }
        let Some(character) = text[offset..].chars().next() else {
            break;
        };
        if character == '"' {
            offset = string_end(text, offset).unwrap_or(text.len());
            continue;
        }
        if matches!(character, '{' | '[' | '(') {
            stack.push((character, offset));
        } else if matches!(character, '}' | ']' | ')') {
            if let Some(&(open, open_offset)) = stack.last()
                && brackets_match(open, character)
            {
                stack.pop();
                let start_line = line_index_for_offset(line_ranges, open_offset);
                let end_line = line_index_for_offset(line_ranges, offset);
                if end_line > start_line {
                    regions.push(FoldRegion {
                        start_line,
                        end_line,
                    });
                }
            }
        }
        offset += character.len_utf8();
    }

    regions.sort_by(|left, right| {
        left.start_line
            .cmp(&right.start_line)
            .then_with(|| right.end_line.cmp(&left.end_line))
    });
    regions
}

fn brackets_match(open: char, close: char) -> bool {
    matches!((open, close), ('{', '}') | ('[', ']') | ('(', ')'))
}

fn syntax_palette(colors: &ThemeColors) -> SyntaxPalette {
    // Keep token roles stable even when the user picks a custom accent.
    let dark = colors.bg.l < 0.5;
    SyntaxPalette {
        key: colors.stat_blue_text,
        string: colors.stat_green_text,
        number: colors.stat_orange_text,
        keyword: hsla(0.76, 0.50, if dark { 0.78 } else { 0.43 }, 1.),
        function: hsla(0.52, 0.66, if dark { 0.69 } else { 0.30 }, 1.),
        punctuation: colors.text_primary.alpha(0.78),
        comment: colors.text_secondary,
        diagnostic: colors.danger,
    }
}

fn code_highlights(
    text: &str,
    language: CodeEditorLanguage,
    palette: &SyntaxPalette,
) -> Vec<HighlightRange> {
    let mut ranges = match resolved_language(text, language) {
        CodeEditorLanguage::JsonNbt => syntax_highlights(text, true, false, palette),
        CodeEditorLanguage::PlainText => Vec::new(),
        CodeEditorLanguage::GenericCode | CodeEditorLanguage::Auto => {
            syntax_highlights(text, false, true, palette)
        }
    };
    ranges.sort_by_key(|range| (range.start, range.end));
    ranges
}

fn resolved_language(text: &str, language: CodeEditorLanguage) -> CodeEditorLanguage {
    match language {
        CodeEditorLanguage::Auto if looks_like_json(text) => CodeEditorLanguage::JsonNbt,
        CodeEditorLanguage::Auto => CodeEditorLanguage::GenericCode,
        language => language,
    }
}

fn looks_like_json(text: &str) -> bool {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix('{') {
        return matches!(rest.trim_start().chars().next(), None | Some('"' | '}'));
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        return matches!(
            rest.trim_start().chars().next(),
            None | Some(']' | '{' | '[' | '"' | '-' | '0'..='9' | 't' | 'f' | 'n')
        );
    }
    false
}

// The existing scanner emits non-overlapping lexical tokens in source order.
// Restart only at an unchanged punctuation token: it is a hard boundary
// for numeric, identifier, string and comment scanning, including lookahead
// used to classify JSON keys and function names.
fn incremental_highlights(
    old: &str,
    new: &str,
    previous: &[HighlightRange],
    language: CodeEditorLanguage,
    palette: &SyntaxPalette,
) -> Vec<HighlightRange> {
    let prefix = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    let suffix = old.as_bytes()[prefix..].iter().rev()
        .zip(new.as_bytes()[prefix..].iter().rev())
        .take_while(|(a, b)| a == b).count();
    let old_suffix = old.len() - suffix;
    let new_suffix = new.len() - suffix;

    let anchor_limit = previous.partition_point(|range| range.end <= prefix);
    let anchor = previous[..anchor_limit].iter().rposition(|range| {
        range.end == range.start + 1
            && matches!(old.as_bytes()[range.start],
                b'{' | b'}' | b'[' | b']' | b'(' | b')' | b':' | b',' | b';')
    });
    let (start, kept) = anchor.map_or((0, 0), |index| (previous[index].start, index));
    let mut ranges = Vec::with_capacity(previous.len());
    ranges.extend_from_slice(&previous[..kept]);

    let mut suffix_cursor = previous.partition_point(|range| range.start < old_suffix);
    let mut converged = None;
    let json = language == CodeEditorLanguage::JsonNbt;
    scan_highlights(new, json, !json, palette, start, &mut ranges, |index| {
        if index < new_suffix { return false; }
        let old_index = old_suffix + (index - new_suffix);
        while previous.get(suffix_cursor).is_some_and(|range| range.start < old_index) {
            suffix_cursor += 1;
        }
        if previous.get(suffix_cursor).is_some_and(|range| range.start == old_index) {
            converged = Some(suffix_cursor);
            true
        } else {
            false
        }
    });
    if let Some(index) = converged {
        ranges.extend(previous[index..].iter().map(|range| HighlightRange {
            start: new_suffix + (range.start - old_suffix),
            end: new_suffix + (range.end - old_suffix),
            color: range.color,
        }));
    }
    ranges
}

fn syntax_highlights(
    text: &str,
    json_keys: bool,
    comments: bool,
    palette: &SyntaxPalette,
) -> Vec<HighlightRange> {
    let mut ranges = Vec::new();
    scan_highlights(text, json_keys, comments, palette, 0, &mut ranges, |_| false);
    ranges
}

fn scan_highlights(
    text: &str,
    json_keys: bool,
    comments: bool,
    palette: &SyntaxPalette,
    mut index: usize,
    ranges: &mut Vec<HighlightRange>,
    mut stop: impl FnMut(usize) -> bool,
) {
    let bytes = text.as_bytes();
    while index < bytes.len() {
        if stop(index) { break; }
        if comments && text[index..].starts_with("//") {
            let end = text[index..]
                .find('\n')
                .map_or(text.len(), |offset| index + offset);
            ranges.push(HighlightRange {
                start: index,
                end,
                color: palette.comment,
            });
            index = end;
            continue;
        }
        if comments && text[index..].starts_with("/*") {
            let end = text[index + 2..]
                .find("*/")
                .map_or(text.len(), |offset| index + offset + 4);
            ranges.push(HighlightRange {
                start: index,
                end,
                color: palette.comment,
            });
            index = end;
            continue;
        }
        let Some(character) = text[index..].chars().next() else {
            break;
        };
        if character.is_whitespace() {
            index += character.len_utf8();
            continue;
        }

        if character == '"' {
            let end = string_end(text, index).unwrap_or(text.len());
            let color = if json_keys && is_json_key(text, end) {
                palette.key
            } else {
                palette.string
            };
            ranges.push(HighlightRange {
                start: index,
                end,
                color,
            });
            index = end;
            continue;
        }

        if character.is_ascii_digit()
            || (character == '-'
                && text[index + character.len_utf8()..]
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_ascii_digit()))
        {
            let end = number_end(text, index);
            ranges.push(HighlightRange {
                start: index,
                end,
                color: palette.number,
            });
            index = end;
            continue;
        }

        if is_identifier_start(character) {
            let end = identifier_end(text, index);
            let identifier = &text[index..end];
            let color = if matches!(
                identifier,
                "true"
                    | "false"
                    | "null"
                    | "let"
                    | "const"
                    | "fn"
                    | "function"
                    | "return"
                    | "if"
                    | "else"
                    | "for"
                    | "while"
                    | "pub"
                    | "struct"
                    | "enum"
                    | "impl"
                    | "use"
                    | "mod"
            ) {
                Some(palette.keyword)
            } else if next_non_whitespace(text, end) == Some('(') {
                Some(palette.function)
            } else {
                None
            };
            if let Some(color) = color {
                ranges.push(HighlightRange {
                    start: index,
                    end,
                    color,
                });
            }
            index = end;
            continue;
        }

        if matches!(
            character,
            '{' | '}' | '[' | ']' | '(' | ')' | ':' | ',' | ';'
        ) {
            let end = index + character.len_utf8();
            ranges.push(HighlightRange {
                start: index,
                end,
                color: palette.punctuation,
            });
            index = end;
            continue;
        }

        index += character.len_utf8();
    }
}

fn format_diagnostics(
    text: &str,
    language: CodeEditorLanguage,
    palette: &SyntaxPalette,
) -> Vec<DiagnosticRange> {
    let mut ranges = Vec::new();
    let mut stack: Vec<(char, usize)> = Vec::new();
    let language = resolved_language(text, language);
    let generic = language == CodeEditorLanguage::GenericCode;
    let mut offset = 0;
    while offset < text.len() {
        if generic && text[offset..].starts_with("//") {
            offset = text[offset..]
                .find('\n')
                .map_or(text.len(), |end| offset + end);
            continue;
        }
        if generic && text[offset..].starts_with("/*") {
            offset = text[offset + 2..]
                .find("*/")
                .map_or(text.len(), |end| offset + end + 4);
            continue;
        }
        let Some(character) = text[offset..].chars().next() else {
            break;
        };
        if character == '"' {
            if let Some(end) = string_end(text, offset) {
                offset = end;
                continue;
            }
            ranges.push(diagnostic_range(offset, text.len(), palette));
            break;
        } else if matches!(character, '{' | '[' | '(') {
            stack.push((character, offset));
        } else if matches!(character, '}' | ']' | ')') {
            if stack
                .last()
                .is_some_and(|(open, _)| brackets_match(*open, character))
            {
                stack.pop();
            } else {
                ranges.push(diagnostic_range(
                    offset,
                    offset + character.len_utf8(),
                    palette,
                ));
            }
        }
        offset += character.len_utf8();
    }

    if language == CodeEditorLanguage::JsonNbt && !text.trim().is_empty() {
        let trimmed = text.trim_start();
        if !matches!(trimmed.chars().next(), Some('{') | Some('[')) {
            ranges.push(diagnostic_range(0, text.len().min(1), palette));
        }
    }

    for (_, offset) in stack {
        ranges.push(diagnostic_range(offset, offset + 1, palette));
    }
    ranges
}

fn diagnostic_range(start: usize, end: usize, palette: &SyntaxPalette) -> DiagnosticRange {
    DiagnosticRange {
        start,
        end,
        color: palette.diagnostic,
    }
}

fn string_end(text: &str, start: usize) -> Option<usize> {
    let mut escaped = false;
    for (offset, character) in text[start + 1..].char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return Some(start + 1 + offset + character.len_utf8());
        }
    }
    None
}

fn is_json_key(text: &str, string_end: usize) -> bool {
    next_non_whitespace(text, string_end) == Some(':')
}

fn next_non_whitespace(text: &str, start: usize) -> Option<char> {
    text[start..]
        .chars()
        .find(|character| !character.is_whitespace())
}

fn number_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut end = start + usize::from(bytes[start] == b'-');
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    if end < bytes.len() && matches!(bytes[end], b'e' | b'E') {
        let exponent_start = end;
        end += 1;
        if end < bytes.len() && matches!(bytes[end], b'+' | b'-') {
            end += 1;
        }
        let digits_start = end;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end == digits_start {
            end = exponent_start;
        }
    }
    end
}

fn identifier_end(text: &str, start: usize) -> usize {
    let mut end = start;
    for (offset, character) in text[start..].char_indices() {
        if offset == 0 {
            end = start + character.len_utf8();
            continue;
        }
        if is_identifier_continue(character) {
            end = start + offset + character.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn is_identifier_start(character: char) -> bool {
    character == '_' || character.is_ascii_alphabetic()
}

fn is_identifier_continue(character: char) -> bool {
    is_identifier_start(character) || character.is_ascii_digit()
}

// Lexical tokens are non-overlapping and sorted. Seek directly into the
// visible row even after a large fold, retaining any multiline comment.
fn tokens_on_line(tokens: &[HighlightRange], line: LineRange) -> &[HighlightRange] {
    let first = tokens.partition_point(|token| token.end <= line.start);
    let rest = &tokens[first..];
    &rest[..rest.partition_point(|token| token.start < line.end)]
}

fn append_line_decorations(
    line_len: usize,
    line_start: usize,
    marked_range: Option<&Range<usize>>,
    highlights: &[HighlightRange],
    text_color: Hsla,
    runs: &mut Vec<DecorationRun>,
) {
    let base_run = DecorationRun {
        len: line_len as u32,
        color: text_color,
        background_color: None,
        background_corner_radius: None,
        background_padding: None,
        underline: None,
        strikethrough: None,
    };

    let line_end = line_start + line_len;
    let mut boundaries = vec![line_start, line_end];
    for highlight in highlights {
        let overlap_start = highlight.start.max(line_start);
        let overlap_end = highlight.end.min(line_end);
        if overlap_start < overlap_end {
            boundaries.push(overlap_start);
            boundaries.push(overlap_end);
        }
    }
    if let Some(marked_range) = marked_range {
        let overlap_start = marked_range.start.max(line_start);
        let overlap_end = marked_range.end.min(line_end);
        if overlap_start < overlap_end {
            boundaries.push(overlap_start);
            boundaries.push(overlap_end);
        }
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    if line_len == 0 || (highlights.is_empty() && marked_range.is_none_or(|range|
        range.end <= line_start || range.start >= line_end))
    {
        runs.push(base_run);
        return;
    }
    let mut active_highlights = BinaryHeap::new();
    let mut next_highlight = 0;
    for range in boundaries.windows(2) {
        let start = range[0];
        let end = range[1];
        if start == end {
            continue;
        }
        while highlights
            .get(next_highlight)
            .is_some_and(|highlight| highlight.start <= start)
        {
            active_highlights.push(next_highlight);
            next_highlight += 1;
        }
        while active_highlights
            .peek()
            .is_some_and(|index| highlights[*index].end <= start)
        {
            active_highlights.pop();
        }
        let highlight = active_highlights.peek().map(|index| &highlights[*index]);
        let marked = marked_range
            .is_some_and(|marked_range| marked_range.start <= start && marked_range.end >= end);
        runs.push(DecorationRun {
            len: (end - start) as u32,
            color: highlight.map_or(base_run.color, |highlight| highlight.color),
            background_color: None,
            background_corner_radius: None,
            background_padding: None,
            underline: marked.then_some(UnderlineStyle {
                color: Some(base_run.color),
                thickness: px(1.0),
                wavy: false,
            }),
            strikethrough: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn ime_geometry_waits_for_hidden_document_caret_to_be_revealed(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        struct EditorFixture(Entity<CodeEditorState>);
        impl gpui::Render for EditorFixture {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    CodeEditor::new(&self.0, &ThemeColors::new(0., None))
                        .w(px(350.))
                        .h(px(160.)),
                )
            }
        }

        let (fixture, visual) = cx.add_window_view(|_, cx| {
            EditorFixture(cx.new(|cx| {
                let mut state = CodeEditorState::new(cx);
                state.set_value("line\n".repeat(80), cx);
                state
            }))
        });
        let editor = visual.update(|window, cx| {
            let editor = fixture.read(cx).0.clone();
            let state = editor.read(cx);
            assert_eq!(state.scroll_offset.y, px(0.));
            assert!(
                state.bounds_for_utf8_range(&(state.cursor_offset()..state.cursor_offset())).is_none(),
            );
            state.focus_handle.clone().focus(window, cx);
            editor
        });
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ni", Some(2..2), window, cx);
            });
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            let state = editor.read(cx);
            assert!(state.scroll_offset.y > px(0.));
            assert!(
                state.bounds_for_utf8_range(&(state.cursor_offset()..state.cursor_offset())).is_some(),
            );
        });
    }

    #[test]
    fn line_geometry_reuse_matches_shifted_suffix_and_folded_text() {
        let visual = |text: &str| collect_visual_lines(&collect_line_ranges(text), &[], &[]);
        let old = "alpha\nβeta\nlast";
        let new = "alpha\ninserted\nβeta\nlast";
        assert_eq!(matching_visual_line_ends(old, &visual(old), new, &visual(new)), (1, 2));
        assert_eq!(matching_visual_line_ends(old, &visual(old), old, &visual(old)), (3, 0));
        let mut folded = visual(old);
        folded[1].folded = true;
        assert_eq!(matching_visual_line_ends(old, &visual(old), old, &folded), (1, 1));
        assert_eq!(matching_visual_line_ends(new, &visual(new), old, &visual(old)), (1, 2));
    }

    #[test]
    fn incremental_highlights_match_full_scanner_across_token_boundaries() {
        let palette = syntax_palette(&crate::ui::theme::ThemeColors::new(0., None));
        let documents = [
            (CodeEditorLanguage::GenericCode, "fn main() {\nlet x = 1e; /* β */\nfoo (x); // note\n}"),
            (CodeEditorLanguage::JsonNbt, r#"{"β": 1e2, "nested": ["x", true, null]}"#),
            (CodeEditorLanguage::GenericCode, "alpha    (\n  \"quoted\\\"value\";\n/* multiline\n */ omega();"),
        ];
        for (language, old) in documents {
            let previous = code_highlights(old, language, &palette);
            let boundaries = old.char_indices().map(|(index, _)| index)
                .chain(std::iter::once(old.len())).collect::<Vec<_>>();
            for (position, &start) in boundaries.iter().enumerate() {
                for &end in boundaries[position..].iter().take(3) {
                    for insertion in ["", "β", "\n", "2", "/*", "*/", "\"", ":", "(", "-"] {
                        let new = format!("{}{}{}", &old[..start], insertion, &old[end..]);
                        let actual = incremental_highlights(old, &new, &previous, language, &palette);
                        let expected = code_highlights(&new, language, &palette);
                        assert_eq!(actual.len(), expected.len(), "{new:?}");
                        for (actual, expected) in actual.iter().zip(&expected) {
                            assert_eq!((actual.start, actual.end), (expected.start, expected.end), "{new:?}");
                            assert_eq!(actual.color, expected.color, "{new:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn json_nbt_highlights_keys_and_literals() {
        let text = r#"{"Name": true, "Count": 3}"#;
        let colors = crate::ui::theme::ThemeColors::new(0., None);
        let highlights =
            code_highlights(text, CodeEditorLanguage::JsonNbt, &syntax_palette(&colors));

        assert!(
            highlights
                .iter()
                .any(|range| &text[range.start..range.end] == r#""Name""#)
        );
        assert!(
            highlights
                .iter()
                .any(|range| &text[range.start..range.end] == "true")
        );
        assert!(
            highlights
                .iter()
                .any(|range| &text[range.start..range.end] == "3")
        );
    }

    #[test]
    fn auto_language_distinguishes_json_from_code_blocks() {
        assert_eq!(
            resolved_language(" {\n  \"name\": 1\n}", CodeEditorLanguage::Auto),
            CodeEditorLanguage::JsonNbt
        );
        assert_eq!(
            resolved_language("{\n  let value = 1;\n}", CodeEditorLanguage::Auto),
            CodeEditorLanguage::GenericCode
        );
    }

    #[test]
    fn comments_keep_their_color_and_do_not_create_folds() {
        let text = "// fn hidden() {\nfn visible() {\n  /* } */\n}\n";
        let palette = syntax_palette(&crate::ui::theme::ThemeColors::new(0., None));
        let highlights = code_highlights(text, CodeEditorLanguage::GenericCode, &palette);
        assert_eq!(highlights[0].color, palette.comment);
        assert!(!highlights.iter().any(|range| {
            range.start < text.find('\n').unwrap_or(text.len()) && range.color == palette.keyword
        }));

        let lines = collect_line_ranges(text);
        let folds = collect_fold_regions(text, &lines, CodeEditorLanguage::GenericCode);
        assert_eq!(folds.len(), 1);
        assert_eq!(folds[0].start_line, 1);
        assert_eq!(folds[0].end_line, 3);
        assert!(format_diagnostics(text, CodeEditorLanguage::GenericCode, &palette).is_empty());
    }

    #[test]
    fn number_highlight_stops_at_operators() {
        assert_eq!(number_end("1+2", 0), 1);
        assert_eq!(number_end("-1.25e+3+2", 0), 8);
        assert_eq!(number_end("1..2", 0), 1);
    }

    #[test]
    fn line_runs_use_only_overlapping_highlights() {
        let base = gpui::rgb(0x000000).into();
        let outer = gpui::rgb(0xff0000).into();
        let inner = gpui::rgb(0x00ff00).into();
        let mut runs = Vec::new();
        append_line_decorations(
            6,
            10,
            None,
            &[
                HighlightRange {
                    start: 10,
                    end: 15,
                    color: outer,
                },
                HighlightRange {
                    start: 12,
                    end: 14,
                    color: inner,
                },
            ],
            base,
            &mut runs,
        );

        assert_eq!(
            runs.iter().map(|run| run.len).collect::<Vec<_>>(),
            [2, 2, 1, 1]
        );
        assert_eq!(
            runs.iter().map(|run| run.color).collect::<Vec<_>>(),
            [outer, inner, outer, base]
        );

        let mut full_line = Vec::new();
        append_line_decorations(
            3,
            0,
            None,
            &[HighlightRange {
                start: 0,
                end: 3,
                color: outer,
            }],
            base,
            &mut full_line,
        );
        assert_eq!(full_line.len(), 1);
        assert_eq!(full_line[0].color, outer);
    }

    #[test]
    fn diagnostics_mark_unclosed_string_and_bad_bracket() {
        let text = r#"{"Name": "Steve]"#;
        let colors = crate::ui::theme::ThemeColors::new(0., None);
        let diagnostics =
            format_diagnostics(text, CodeEditorLanguage::JsonNbt, &syntax_palette(&colors));

        assert!(!diagnostics.is_empty());
    }

    #[test]
    fn json_highlights_use_multiple_colors() {
        let text = r#"{"Name": true, "Count": 3}"#;
        let colors = crate::ui::theme::ThemeColors::new(0., None);
        let highlights =
            code_highlights(text, CodeEditorLanguage::JsonNbt, &syntax_palette(&colors));

        let key_color = highlights
            .iter()
            .find(|range| &text[range.start..range.end] == r#""Name""#)
            .map(|range| range.color)
            .expect("json key highlight should exist");
        let bool_color = highlights
            .iter()
            .find(|range| &text[range.start..range.end] == "true")
            .map(|range| range.color)
            .expect("json bool highlight should exist");
        let number_color = highlights
            .iter()
            .find(|range| &text[range.start..range.end] == "3")
            .map(|range| range.color)
            .expect("json number highlight should exist");

        assert_ne!(key_color, bool_color);
        assert_ne!(bool_color, number_color);
    }

    #[test]
    fn syntax_palette_changes_between_light_and_dark_themes() {
        let light = syntax_palette(&crate::ui::theme::ThemeColors::new(0., None));
        let dark = syntax_palette(&crate::ui::theme::ThemeColors::new(1., None));

        assert_ne!(light.key, dark.key);
        assert_ne!(light.string, dark.string);
        assert_ne!(light.diagnostic, dark.diagnostic);
    }

    #[test]
    fn fold_regions_cover_nested_multiline_blocks() {
        let text = "{\n  \"Outer\": {\n    \"Inner\": 1\n  }\n}";
        let lines = collect_line_ranges(text);
        let regions = collect_fold_regions(text, &lines, CodeEditorLanguage::JsonNbt);

        assert!(
            regions
                .iter()
                .any(|region| region.start_line == 0 && region.end_line == 4)
        );
        assert!(
            regions
                .iter()
                .any(|region| region.start_line == 1 && region.end_line == 3)
        );
    }

    #[test]
    fn fold_marker_uses_outer_region_when_blocks_start_on_same_line() {
        let text = "{ [\n  1\n]\n}";
        let lines = collect_line_ranges(text);
        let regions = collect_fold_regions(text, &lines, CodeEditorLanguage::JsonNbt);
        assert_eq!(regions[0].start_line, 0);
        assert_eq!(regions[0].end_line, 3);
    }

    #[test]
    fn collapsed_visual_lines_skip_hidden_region() {
        let text = "{\n  \"Outer\": {\n    \"Inner\": 1\n  }\n}";
        let lines = collect_line_ranges(text);
        let regions = collect_fold_regions(text, &lines, CodeEditorLanguage::JsonNbt);
        let visual_lines = collect_visual_lines(&lines, &regions, &[1]);

        assert_eq!(visual_lines.len(), 3);
        assert!(visual_lines[1].folded);
        assert_eq!(visual_lines[2].source_line, 4);
    }

    #[test]
    fn visual_lines_are_expanded_by_default() {
        let text = "{\n  \"Inner\": {\n    \"Value\": 1\n  }\n}";
        let lines = collect_line_ranges(text);
        let regions = collect_fold_regions(text, &lines, CodeEditorLanguage::JsonNbt);
        let visual_lines = collect_visual_lines(&lines, &regions, &[]);

        assert_eq!(visual_lines.len(), lines.len());
        assert!(visual_lines[0].foldable);
        assert!(!visual_lines.iter().any(|line| line.folded));
    }

    #[test]
    fn fold_marker_hit_area_matches_gutter_position() {
        let editor = Bounds::new(point(px(30.0), px(160.0)), size(px(900.0), px(400.0)));
        let marker = fold_marker_bounds(editor, px(60.0), px(200.0), px(20.0));

        assert_eq!(marker.left(), px(72.0));
        assert_eq!(marker.left() - line_number_right(editor, px(60.0)), px(FOLD_NUMBER_GAP));
        assert_eq!(marker.right(), editor.left() + px(60.));
        assert_eq!(marker.top(), px(200.0));
        assert!(marker.contains(&point(px(80.0), px(210.0))));
        assert!(!marker.contains(&point(px(45.0), px(210.0))));
    }

    #[test]
    fn code_font_prefers_local_fixed_pitch_face_over_ui_font() {
        let families = ["Segoe UI", "Consolas", "Cascadia Mono"].map(String::from);
        assert_eq!(code_font_family(&families), "Cascadia Mono");
        assert_eq!(code_font_family(&families[..2]), "Consolas");
        assert_eq!(code_font_family(&[]), "monospace");
    }

    #[test]
    fn deferred_font_catalog_replaces_the_initial_fallback() {
        let mut typeface = CodeTypeface::default();
        let initial: Arc<[String]> = Arc::from(["Segoe UI".to_owned()]);
        assert_eq!(typeface.resolve(initial.clone()), "monospace");
        assert_eq!(typeface.resolve(initial), "monospace");
        let prepared = Arc::from(["Segoe UI".to_owned(), "Consolas".to_owned()]);
        assert_eq!(typeface.resolve(prepared), "Consolas");
    }

    #[test]
    fn gutter_tracks_source_digits_and_real_font_advance() {
        assert_eq!(measured_gutter_width(1, px(7.)), measured_gutter_width(99, px(7.)));
        assert_eq!(measured_gutter_width(100, px(7.)), px(52.));
        assert_eq!(measured_gutter_width(999, px(7.25)), px(53.));
        assert_eq!(measured_gutter_width(1000, px(7.25)), px(60.));
    }

    #[test]
    fn scroll_lanes_never_cover_text_or_create_phantom_narrow_window_overflow() {
        let bounds = size(px(295.), px(220.));
        assert_eq!(editor_viewport(bounds, size(px(290.), px(218.))), bounds);
        assert_eq!(editor_viewport(bounds, size(px(275.), px(280.))), size(px(283.), px(220.)));
        assert_eq!(editor_viewport(bounds, size(px(305.), px(189.))), size(px(295.), px(208.)));
        // Both the X-first and Y-first paths can make the other axis overflow.
        let both = size(px(283.), px(208.));
        assert_eq!(editor_viewport(bounds, size(px(290.), px(260.))), both);
        assert_eq!(editor_viewport(bounds, size(px(300.), px(212.))), both);
        assert_eq!(editor_viewport(size(px(6.), px(5.)), size(px(300.), px(212.))), size(px(0.), px(0.)));
    }

    #[test]
    fn scrollbar_drags_reach_both_edges_and_leave_travel_on_short_tracks() {
        for length in [20., 72., 820.] {
            let track = px(length);
            let start = thumb_span(track, px(300.), px(2200.), px(0.));
            let end = thumb_span(track, px(300.), px(2200.), px(2200.));
            assert_eq!(start.0, px(0.));
            assert_eq!(start.1, end.1);
            assert!(end.0 > px(0.));
            assert_eq!(end.0 + end.1, track);
        }
    }

    #[test]
    fn composition_tracks_relative_utf16_after_non_ascii_prefix() {
        let start = "世界：".len();
        let preedit = "汉😀字";
        let selected = composition_selection(start, preedit, Some(1..3));
        assert_eq!(&"世界：汉😀字"[selected], "😀");
        let end = start + preedit.len();
        assert_eq!(composition_selection(start, preedit, None), end..end);
        assert_eq!(composition_selection(start, preedit, Some(10..100)), end..end);
        assert_eq!(composition_selection(start, "", Some(1..1)), start..start);
    }

    #[test]
    fn visible_tokens_retain_multiline_comment_across_folded_gap() {
        let text = "let name = 1;\n/* folded\ncontinued */\nreturn true;";
        let colors = ThemeColors::new(0., None);
        let tokens = code_highlights(text, CodeEditorLanguage::GenericCode, &syntax_palette(&colors));
        let lines = collect_line_ranges(text);
        let middle = tokens_on_line(&tokens, lines[2]);
        assert_eq!(middle.len(), 1);
        assert_eq!(&text[middle[0].start..middle[0].end], "/* folded\ncontinued */");
        let last = tokens_on_line(&tokens, lines[3]);
        assert_eq!(&text[last[0].start..last[0].end], "return");
    }

    #[test]
    fn scroll_offset_is_clamped_to_content_bounds() {
        let offset = point(px(900.0), px(-20.0));
        let content = size(px(1000.0), px(800.0));
        let viewport = size(px(320.0), px(240.0));

        assert_eq!(
            clamp_scroll_offset(offset, content, viewport),
            point(px(680.0), px(0.0))
        );
    }

    #[test]
    fn horizontal_cursor_reveal_keeps_cursor_right_of_gutter() {
        assert_eq!(
            reveal_cursor_left(px(120.0), px(180.0), px(100.0)),
            px(20.0)
        );
        assert_eq!(
            reveal_cursor_left(px(300.0), px(180.0), px(100.0)),
            px(180.0)
        );
    }

    #[test]
    fn horizontal_text_clip_excludes_gutter() {
        let bounds = Bounds::new(point(px(30.0), px(160.0)), size(px(900.0), px(400.0)));
        let text_bounds = editor_text_bounds(bounds, px(60.0));

        assert_eq!(text_bounds.left(), px(90.0));
        assert_eq!(text_bounds.right(), bounds.right());
    }

    #[test]
    fn visible_line_range_limits_work_to_viewport_with_overscan() {
        assert_eq!(
            visible_line_range(px(2_000.0), px(200.0), px(20.0), 10_000),
            97..112
        );
        assert_eq!(visible_line_range(px(0.0), px(200.0), px(20.0), 5), 0..5);
    }

    #[test]
    fn wheel_delta_maps_to_positive_scroll_offset_when_scrolling_down() {
        assert_eq!(
            scroll_offset_delta(point(px(0.0), px(-40.0)), false),
            point(px(0.0), px(40.0))
        );
        assert_eq!(
            scroll_offset_delta(point(px(0.0), px(-40.0)), true),
            point(px(40.0), px(0.0))
        );
    }

    #[test]
    fn scrollbar_axis_detection_prefers_scrollbars_over_text_selection() {
        let vertical = Bounds::new(point(px(286.0), px(12.0)), size(px(10.0), px(64.0)));
        let horizontal = Bounds::new(point(px(12.0), px(186.0)), size(px(72.0), px(10.0)));

        assert_eq!(
            scrollbar_axis_at_position(
                point(px(290.0), px(40.0)),
                Some(vertical),
                Some(horizontal)
            ),
            Some(ScrollbarAxis::Vertical)
        );
        assert_eq!(
            scrollbar_axis_at_position(
                point(px(40.0), px(190.0)),
                Some(vertical),
                Some(horizontal)
            ),
            Some(ScrollbarAxis::Horizontal)
        );
        assert_eq!(
            scrollbar_axis_at_position(
                point(px(120.0), px(80.0)),
                Some(vertical),
                Some(horizontal)
            ),
            None
        );
    }

    #[test]
    fn stale_pointer_release_keeps_active_left_drag() {
        let mut is_selecting = true;
        let mut scrollbar_drag = Some(ScrollbarDrag {
            axis: ScrollbarAxis::Vertical,
            pointer_origin: point(px(0.0), px(0.0)),
            scroll_origin: point(px(0.0), px(0.0)),
        });

        let release = release_stale_pointer_interaction(
            &mut is_selecting,
            &mut scrollbar_drag,
            Some(MouseButton::Left),
        );

        assert_eq!(release, CodeEditorPointerRelease::default());
        assert!(is_selecting);
        assert!(scrollbar_drag.is_some());
    }

    #[test]
    fn stale_pointer_release_clears_selection_and_scrollbar_drag() {
        let mut is_selecting = true;
        let mut scrollbar_drag = Some(ScrollbarDrag {
            axis: ScrollbarAxis::Horizontal,
            pointer_origin: point(px(1.0), px(2.0)),
            scroll_origin: point(px(3.0), px(4.0)),
        });

        let release =
            release_stale_pointer_interaction(&mut is_selecting, &mut scrollbar_drag, None);

        assert_eq!(
            release,
            CodeEditorPointerRelease {
                interaction: true,
                scrollbar_drag: true,
            }
        );
        assert!(!is_selecting);
        assert!(scrollbar_drag.is_none());
    }
}
