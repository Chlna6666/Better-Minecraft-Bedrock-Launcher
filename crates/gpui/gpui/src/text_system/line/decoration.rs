use crate::{Hsla, Pixels, StrikethroughStyle, TextBackgroundPadding, TextRun, UnderlineStyle};

/// Visual decoration applied to a run of text.
#[derive(Debug, Clone)]
pub struct DecorationRun {
    /// UTF-8 byte length.
    pub len: u32,
    /// Foreground color.
    pub color: Hsla,
    /// Optional background color.
    pub background_color: Option<Hsla>,
    /// Background corner radius.
    pub background_corner_radius: Option<Pixels>,
    /// Background padding.
    pub background_padding: Option<TextBackgroundPadding>,
    /// Underline style.
    pub underline: Option<UnderlineStyle>,
    /// Strikethrough style.
    pub strikethrough: Option<StrikethroughStyle>,
}

// Most labels have one style. Rich text spills without inflating every cached line.
pub(crate) type DecorationRuns = smallvec::SmallVec<[DecorationRun; 2]>;

pub(crate) fn push_decoration_run(decoration_runs: &mut DecorationRuns, run: &TextRun, len: usize) {
    if let Some(last_run) = decoration_runs.last_mut()
        && last_run.color == run.color
        && last_run.underline == run.underline
        && last_run.strikethrough == run.strikethrough
        && last_run.background_color == run.background_color
        && last_run.background_corner_radius == run.background_corner_radius
        && last_run.background_padding == run.background_padding
    {
        last_run.len += len as u32;
    } else {
        decoration_runs.push(DecorationRun {
            len: len as u32,
            color: run.color,
            background_color: run.background_color,
            background_corner_radius: run.background_corner_radius,
            background_padding: run.background_padding,
            underline: run.underline,
            strikethrough: run.strikethrough,
        });
    }
}

/// Split UTF-8 runs over hard line breaks without cloning fonts or modifying the source.
pub(crate) struct TextRunCursor<'a> {
    runs: &'a [TextRun],
    offset: usize,
}

impl<'a> TextRunCursor<'a> {
    pub(crate) fn new(runs: &'a [TextRun]) -> Self {
        Self { runs, offset: 0 }
    }

    pub(crate) fn consume(
        &mut self,
        mut len: usize,
        mut visit: impl FnMut(&'a TextRun, usize),
    ) -> bool {
        while len != 0 {
            let Some(run) = self.runs.first() else {
                return false;
            };
            let take = len.min(run.len - self.offset);
            if take != 0 {
                visit(run, take);
                len -= take;
                self.offset += take;
            }
            if self.offset == run.len {
                self.runs = &self.runs[1..];
                self.offset = 0;
            }
        }
        true
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        self.runs.iter().all(|run| run.len == 0)
    }
}
