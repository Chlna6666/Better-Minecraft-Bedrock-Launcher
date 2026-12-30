use std::ops::Range;

pub(super) fn utf8_offset_for_utf16(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (i, ch) in text.char_indices() {
        if units >= offset {
            return i;
        }
        units += ch.len_utf16();
    }
    text.len()
}

/// The IME gives a UTF-16 selection relative to the replacement preedit string,
/// not the document. The logical selection always uses the final byte offsets.
pub(super) fn composition_selection(
    start: usize,
    preedit: &str,
    selection: Option<Range<usize>>,
) -> Range<usize> {
    if let Some(range) = selection {
        let first = start + utf8_offset_for_utf16(preedit, range.start);
        let last = start + utf8_offset_for_utf16(preedit, range.end);
        first.min(last)..first.max(last)
    } else {
        let end = start + preedit.len();
        end..end
    }
}
