use crate::{Pixels, point, px};
use itertools::Itertools as _;
use smallvec::SmallVec;

use super::super::LineWrapper;
use super::{ShapedRun, WrapBoundary};

/// A laid out and styled line of text.
#[derive(Default, Debug)]
pub struct LineLayout {
    /// Font size.
    pub font_size: Pixels,
    /// Line width.
    pub width: Pixels,
    /// Line ascent.
    pub ascent: Pixels,
    /// Line descent.
    pub descent: Pixels,
    /// Shaped runs.
    pub runs: Vec<ShapedRun>,
    /// UTF-8 byte length.
    pub len: usize,
}

impl LineLayout {
    /// Return the character index at the given x coordinate.
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        if x >= self.width {
            return None;
        }
        for run in self.runs.iter().rev() {
            for glyph in run.glyphs.iter().rev() {
                if glyph.position.x <= x {
                    return Some(glyph.index);
                }
            }
        }
        Some(0)
    }

    /// Return the closest character boundary to the given x coordinate.
    pub fn closest_index_for_x(&self, x: Pixels) -> usize {
        let mut previous_index = 0;
        let mut previous_x = px(0.);
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.position.x >= x {
                    return if glyph.position.x - x < x - previous_x {
                        glyph.index
                    } else {
                        previous_index
                    };
                }
                previous_index = glyph.index;
                previous_x = glyph.position.x;
            }
        }
        if self.len == 1 && x <= self.width / 2. {
            0
        } else {
            self.len
        }
    }

    /// Return the x coordinate for a character index.
    pub fn x_for_index(&self, index: usize) -> Pixels {
        self.runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .find(|glyph| glyph.index >= index)
            .map_or(self.width, |glyph| glyph.position.x)
    }

    /// Splits this layout at a UTF-8 byte index into prefix and suffix layouts.
    ///
    /// Glyph positions and byte indices in the suffix are rebased to the new origin.
    pub fn split_at(&self, byte_index: usize) -> (LineLayout, LineLayout) {
        assert!(byte_index <= self.len, "split boundary exceeds line length");
        let x_offset = self.x_for_index(byte_index);
        let mut left_runs = Vec::new();
        let mut right_runs = Vec::new();

        for run in &self.runs {
            let split_pos = run.glyphs.partition_point(|glyph| glyph.index < byte_index);
            if split_pos > 0 {
                left_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: run.glyphs[..split_pos].to_vec(),
                });
            }
            if split_pos < run.glyphs.len() {
                let glyphs = run.glyphs[split_pos..]
                    .iter()
                    .map(|glyph| {
                        let mut glyph = glyph.clone();
                        glyph.position = point(glyph.position.x - x_offset, glyph.position.y);
                        glyph.index -= byte_index;
                        glyph
                    })
                    .collect();
                right_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs,
                });
            }
        }

        (
            LineLayout {
                font_size: self.font_size,
                width: x_offset,
                ascent: self.ascent,
                descent: self.descent,
                runs: left_runs,
                len: byte_index,
            },
            LineLayout {
                font_size: self.font_size,
                width: self.width - x_offset,
                ascent: self.ascent,
                descent: self.descent,
                runs: right_runs,
                len: self.len - byte_index,
            },
        )
    }
    /// Return the font used at a character index.
    pub fn font_id_for_index(&self, index: usize) -> Option<crate::FontId> {
        self.runs.iter().find_map(|run| {
            run.glyphs
                .iter()
                .any(|glyph| glyph.index >= index)
                .then_some(run.font_id)
        })
    }

    pub(super) fn compute_wrap_boundaries(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
        cached: &mut Option<Box<WrapPlan>>,
    ) -> SmallVec<[WrapBoundary; 1]> {
        let mut boundaries = SmallVec::new();
        let limit = max_lines.unwrap_or(usize::MAX).saturating_sub(1);
        if self.width <= wrap_width || limit == 0 {
            return boundaries;
        }

        let plan = cached.get_or_insert_with(|| Box::new(WrapPlan::new(self, text)));
        let estimated = (self.width / wrap_width).ceil() as usize;
        boundaries.reserve(estimated.min(limit).min(plan.steps.len()));
        let mut sources = plan.sources.as_slice();
        let mut previous = 0;
        let mut predicted = 0;
        let mut start = 0;
        let mut x = Pixels::ZERO;
        while start < plan.steps.len() {
            let steps = &plan.steps[start..];
            let overflow = |step: &WrapStep| step.end - x > wrap_width;
            // Adjacent rows usually fit similar numbers of clusters. Check
            // the previous row's length, then correct it in either direction.
            // Reordered advances must keep the original first-overflow scan.
            let count = if !plan.ordered {
                steps.iter().position(overflow).unwrap_or(steps.len())
            } else if start == 0 {
                steps.partition_point(|step| !overflow(step))
            } else {
                let mut i = predicted.min(steps.len());
                while i > 0 && overflow(&steps[i - 1]) {
                    i -= 1;
                }
                while i < steps.len() && !overflow(&steps[i]) {
                    i += 1;
                }
                i
            };
            let Some(visible) = steps.get(..=count) else {
                break;
            };
            let offset = if plan.has_soft {
                visible.iter().rposition(|step| step.soft).unwrap_or(count)
            } else {
                // Long unbroken identifiers and paths have no eligible soft
                // boundary; keep the original fallback without rescanning.
                count
            };
            let chosen = start + offset;
            while sources.len() > 1 && sources[1].0 <= chosen {
                sources = &sources[1..];
            }
            let (from, mut boundary) = sources[0];
            boundary.glyph_ix += chosen - from;
            boundaries.push(boundary);
            if boundaries.len() == limit {
                break;
            }
            x = self.runs[boundary.run_ix].glyphs[boundary.glyph_ix]
                .position
                .x;
            // The original greedy scan has consumed all candidates through the overflow.
            predicted = chosen - previous;
            previous = chosen + 1;
            start += count + 1;
        }
        boundaries
    }
}

// Index only the clusters that can be wrapped. Consecutive glyphs share one
// source address, so ordinary text needs no pair of usize indices per glyph.
pub(super) struct WrapPlan {
    steps: Vec<WrapStep>,
    sources: SmallVec<[(usize, WrapBoundary); 1]>,
    ordered: bool,
    has_soft: bool,
}

struct WrapStep {
    end: Pixels,
    soft: bool,
}

impl WrapPlan {
    fn new(layout: &LineLayout, text: &str) -> Self {
        // Derived from Zed f126950f9d and GPUI Fast fd15f82 (Apache-2.0).
        // Only ICU opportunities at actual cluster starts survive shaping.
        let mut flags = vec![0u8; text.len()];
        for glyph in layout.runs.iter().flat_map(|run| &run.glyphs) {
            if let Some(flag) = flags.get_mut(glyph.index) {
                *flag = 1;
            }
        }
        for index in LineWrapper::break_indices(text) {
            if let Some(flag @ 1) = flags.get_mut(index) {
                *flag = 2;
            }
        }

        let mut clusters = layout
            .runs
            .iter()
            .enumerate()
            .flat_map(|(run_ix, run)| {
                run.glyphs
                    .iter()
                    .enumerate()
                    .map(move |(glyph_ix, glyph)| (WrapBoundary { run_ix, glyph_ix }, glyph))
            })
            .dedup_by(|(_, a), (_, b)| a.index == b.index)
            .peekable();

        let mut steps = Vec::with_capacity(layout.runs.iter().map(|run| run.glyphs.len()).sum());
        let mut sources = SmallVec::new();
        let mut previous = None;
        let mut next = None;
        let mut has_soft = false;
        while let Some((boundary, glyph)) = clusters.next() {
            let index = glyph.index;
            let Some(&byte) = text.as_bytes().get(index) else {
                continue;
            };
            if byte == b'\n' {
                continue;
            }
            // Adjacent visual glyphs can move in either logical direction.
            let soft = byte != b' '
                && previous.replace(index).is_some_and(|prev: usize| {
                    flags[prev.min(index) + 1..=prev.max(index)].contains(&2)
                });
            if boundary.run_ix == 0 && boundary.glyph_ix == 0 {
                continue;
            }
            if next != Some(boundary) {
                sources.push((steps.len(), boundary));
            }
            next = Some(WrapBoundary {
                glyph_ix: boundary.glyph_ix + 1,
                ..boundary
            });
            let end = clusters.peek().map_or(layout.width, |(_, g)| g.position.x);
            has_soft |= soft;
            steps.push(WrapStep { end, soft });
        }
        let ordered = steps.iter().map(|step| step.end).is_sorted();
        Self {
            steps,
            sources,
            ordered,
            has_soft,
        }
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;
    use crate::{FontId, GlyphId, ShapedGlyph};

    fn line(len: usize, glyphs: &[(usize, f32)]) -> LineLayout {
        LineLayout {
            width: px(len as f32 * 10.),
            len,
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: glyphs
                    .iter()
                    .copied()
                    .map(|(index, x)| ShapedGlyph {
                        id: GlyphId(0),
                        index,
                        position: point(px(x), px(0.)),
                        render_offset: Default::default(),
                        font_size: px(12.),
                        is_emoji: false,
                        is_cjk: false,
                    })
                    .collect(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn repeated_wrap_of_unbroken_text_keeps_exact_boundaries() {
        let text = "a".repeat(256);
        let glyphs = (0..text.len()).map(|i| (i, i as f32 * 10.))
            .collect::<Vec<_>>();
        let layout = line(text.len(), &glyphs);
        let mut plan = None;
        for columns in [8, 16, 4, 8] {
            let actual = layout.compute_wrap_boundaries(
                &text, px(columns as f32 * 10.), None, &mut plan,
            );
            assert!(!plan.as_ref().unwrap().has_soft);
            assert_eq!(actual.iter().map(|b| b.glyph_ix).collect::<Vec<_>>(),
                (columns..text.len()).step_by(columns).collect::<Vec<_>>());
        }

        let text = "word ".repeat(32);
        let glyphs = (0..text.len()).map(|i| (i, i as f32 * 10.))
            .collect::<Vec<_>>();
        let layout = line(text.len(), &glyphs);
        let mut plan = None;
        let _ = layout.compute_wrap_boundaries(&text, px(80.), None, &mut plan);
        assert!(plan.as_ref().unwrap().has_soft);
    }

    #[test]
    fn rewrap_preserves_visual_order_with_nonmonotonic_advances() {
        let layout = line(5, &[(0, 0.), (1, 10.), (2, 25.), (3, 12.), (4, 39.)]);
        let mut plan = None;
        let mut wrap = |width, limit| {
            layout
                .compute_wrap_boundaries("abcde", px(width), limit, &mut plan)
                .iter()
                .map(|b| b.glyph_ix)
                .collect::<Vec<_>>()
        };
        assert_eq!(wrap(18., None), [1, 3, 4]);
        assert_eq!(wrap(32., Some(2)), [3]);
        assert_eq!(wrap(32., None), [3, 4]);
        assert!(wrap(18., Some(1)).is_empty());
    }

    #[test]
    fn shaped_wrap_does_not_split_a_glyph_cluster() {
        let layout = line(3, &[(0, 0.), (1, 10.), (1, 14.), (2, 20.)]);
        let boundaries = layout.compute_wrap_boundaries("abc", px(17.), None, &mut None);
        assert_eq!(
            boundaries[0],
            WrapBoundary {
                run_ix: 0,
                glyph_ix: 1
            }
        );
        assert!(boundaries.iter().all(|boundary| boundary.glyph_ix != 2));
    }
}
