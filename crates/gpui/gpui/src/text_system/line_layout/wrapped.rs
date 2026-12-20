use crate::{Pixels, Point, Size, point};
use smallvec::SmallVec;
use std::sync::Arc;

use super::{LineLayout, ShapedRun};

/// A line of text that has been wrapped to fit a given width
#[derive(Default, Debug)]
pub struct WrappedLineLayout {
    /// The line layout, pre-wrapping.
    pub unwrapped_layout: Arc<LineLayout>,

    /// The boundaries at which the line was wrapped
    pub wrap_boundaries: SmallVec<[WrapBoundary; 1]>,

    /// The width of the line, if it was wrapped
    pub wrap_width: Option<Pixels>,
}

/// A boundary at which a line was wrapped
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WrapBoundary {
    /// The index in the run just before the line was wrapped
    pub run_ix: usize,
    /// The index of the glyph just before the line was wrapped
    pub glyph_ix: usize,
}

impl WrappedLineLayout {
    /// The length of the underlying text, in utf8 bytes.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.unwrapped_layout.len
    }

    /// The width of this line, in pixels, whether or not it was wrapped.
    pub fn width(&self) -> Pixels {
        self.wrap_width
            .unwrap_or(Pixels::MAX)
            .min(self.unwrapped_layout.width)
    }

    /// The size of the whole wrapped text, for the given line_height.
    /// can span multiple lines if there are multiple wrap boundaries.
    pub fn size(&self, line_height: Pixels) -> Size<Pixels> {
        Size {
            width: self.width(),
            height: line_height * (self.wrap_boundaries.len() + 1),
        }
    }

    /// The ascent of a line in this layout
    pub fn ascent(&self) -> Pixels {
        self.unwrapped_layout.ascent
    }

    /// The descent of a line in this layout
    pub fn descent(&self) -> Pixels {
        self.unwrapped_layout.descent
    }

    /// The wrap boundaries in this layout
    pub fn wrap_boundaries(&self) -> &[WrapBoundary] {
        &self.wrap_boundaries
    }

    /// The font size of this layout
    pub fn font_size(&self) -> Pixels {
        self.unwrapped_layout.font_size
    }

    /// The runs in this layout, sans wrapping
    pub fn runs(&self) -> &[ShapedRun] {
        &self.unwrapped_layout.runs
    }

    /// The index corresponding to a given position in this layout for the given line height.
    ///
    /// See also [`Self::closest_index_for_position`].
    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, false)
    }

    /// The closest index to a given position in this layout for the given line height.
    ///
    /// Closest means the character boundary closest to the given position.
    ///
    /// See also [`LineLayout::closest_index_for_x`].
    pub fn closest_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, true)
    }

    fn _index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
        closest: bool,
    ) -> Result<usize, usize> {
        let row = (position.y / line_height) as usize;
        if row > self.wrap_boundaries.len() {
            return Err(0);
        }
        let (start, left) = row
            .checked_sub(1)
            .map_or((0, Pixels::ZERO), |i| self.row_end(i));
        let (end, right) = self.row_end(row);
        let x = position.x + left;
        if x < left {
            Err(start)
        } else if x >= right {
            Err(end)
        } else if closest {
            Ok(self.unwrapped_layout.closest_index_for_x(x))
        } else {
            // A zero-width boundary glyph can sit a few ulps past the line width.
            self.unwrapped_layout.index_for_x(x).ok_or(end)
        }
    }

    fn row_end(&self, row: usize) -> (usize, Pixels) {
        if let Some(boundary) = self.wrap_boundaries.get(row) {
            let glyph = &self.runs()[boundary.run_ix].glyphs[boundary.glyph_ix];
            (glyph.index, glyph.position.x)
        } else {
            (self.len(), self.unwrapped_layout.width)
        }
    }

    /// Returns the pixel position for the given byte index.
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        let mut start = 0;
        for row in 0..=self.wrap_boundaries.len() {
            let (end, _) = self.row_end(row);
            if index > end {
                start = end;
                continue;
            }

            // Visual order can differ from byte order. The first glyph at or
            // beyond index must also be at or beyond start, so scan only once.
            let mut glyphs = self.runs().iter().flat_map(|run| &run.glyphs);
            let mut x = Pixels::ZERO;
            if let Some(first) = glyphs.find(|glyph| glyph.index >= start)
                && first.index < index
            {
                let target = glyphs
                    .find(|glyph| glyph.index >= index)
                    .map_or(self.unwrapped_layout.width, |glyph| glyph.position.x);
                x = target - first.position.x;
            }
            return Some(point(x, row as f32 * line_height));
        }
        None
    }
}
