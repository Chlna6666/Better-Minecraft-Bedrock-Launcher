//! Stable geometry for the synthetic terminal. Price strings never drive column allocation.
use gpui::{Bounds, Div, Pixels, Point, SharedString, div, prelude::*, px, rgb};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, rc::Rc};

use super::{LANES, Totals};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Columns {
    Stable,
    ReflowStress,
}

const WIDTHS: [f32; 3] = [35., 64., 42.];
const GUTTER: f32 = 4.;
const TOLERANCE: f32 = 0.05;

fn cell(value: SharedString, width: f32, right: bool) -> Div {
    div()
        .flex_none()
        .w(px(width))
        .min_w(px(width))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .when(right, |d| d.text_right())
        .child(value)
}

pub(super) fn stable_cells(
    symbol: SharedString,
    price: SharedString,
    quantity: SharedString,
    depth: Div,
    price_tone: u32,
) -> Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .w_full()
        .px(px(4.))
        .gap(px(GUTTER))
        .overflow_hidden()
        .child(cell(symbol, WIDTHS[0], false))
        .child(cell(price, WIDTHS[1], true).text_color(rgb(price_tone)))
        .child(cell(quantity, WIDTHS[2], true))
        .child(depth)
}

pub(super) type Probe = Rc<RefCell<Geometry>>;

#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize)]
pub(crate) struct GeometryReport {
    pub row_column_samples: usize,
    pub header_column_samples: usize,
    pub frames_checked: usize,
    pub anchor_comparisons: usize,
    pub explicit_scroll_frames: usize,
    pub explicit_resize_frames: usize,
    pub max_column_error_px: f32,
    pub row_height_samples: usize,
    pub explicit_tall_row_samples: usize,
    pub max_row_height_error_px: f32,
    pub header_row_alignment_samples: usize,
    pub max_header_row_alignment_error_px: f32,
}

#[derive(Default)]
pub(super) struct Geometry {
    pub report: GeometryReport,
    latest_headers: [Option<Bounds<Pixels>>; LANES],
    header_first_column: [Option<Pixels>; LANES],
    previous_headers: [Option<Bounds<Pixels>>; LANES],
    previous_scroll: Option<[(Point<Pixels>, usize); LANES]>,
    previous_totals: Option<Totals>,
    failure: Option<String>,
}

impl Geometry {
    pub fn columns(&mut self, bounds: &[Bounds<Pixels>], lane: usize, header: bool) {
        if header {
            self.report.header_column_samples += 1;
        } else {
            self.report.row_column_samples += 1;
        }
        if bounds.len() != 4 {
            self.failure
                .get_or_insert_with(|| format!("expected 4 columns, got {}", bounds.len()));
            return;
        }
        let first = bounds[0].origin.x;
        if header {
            self.header_first_column[lane] = Some(first);
        } else if let Some(header_x) = self.header_first_column[lane] {
            let error = f32::from(first - header_x).abs();
            self.report.header_row_alignment_samples += 1;
            self.report.max_header_row_alignment_error_px =
                self.report.max_header_row_alignment_error_px.max(error);
            if error > TOLERANCE {
                self.failure.get_or_insert_with(|| {
                    format!("pane {lane}: header and row left edges differ by {error:.3}px")
                });
            }
        }
        let mut start = 0.;
        let mut error = 0_f32;
        for (index, measured) in bounds.iter().enumerate() {
            let left = f32::from(measured.origin.x - first);
            error = error.max((left - start).abs());
            if let Some(width) = WIDTHS.get(index) {
                error = error.max((f32::from(measured.size.width) - width).abs());
                start += width + GUTTER;
            }
        }
        self.report.max_column_error_px = self.report.max_column_error_px.max(error);
        if error > TOLERANCE {
            self.failure.get_or_insert_with(|| {
                format!(
                    "{} cells shifted by {error:.3} logical px: {bounds:?}",
                    if header { "header" } else { "row" }
                )
            });
        }
    }

    pub fn row_height(&mut self, lane: usize, row: usize, height: Pixels, tall: bool) {
        let expected = super::STABLE_ROW_PX + if tall { 3. } else { 0. };
        let error = (f32::from(height) - expected).abs();
        self.report.row_height_samples += 1;
        self.report.explicit_tall_row_samples += usize::from(tall);
        self.report.max_row_height_error_px = self.report.max_row_height_error_px.max(error);
        if error > TOLERANCE {
            self.failure.get_or_insert_with(|| {
                format!("pane {lane}, row {row}: measured height {height:?} != {expected}px")
            });
        }
    }
    pub fn panel(&mut self, panel: usize, bounds: Vec<Bounds<Pixels>>) {
        if let [header, body] = bounds.as_slice() {
            self.latest_headers[panel] = Some(*header);
            if f32::from(header.bottom() - body.top()).abs() > TOLERANCE {
                self.failure.get_or_insert_with(|| {
                    format!("pane {panel} header no longer meets its local scrolling body")
                });
            }
        } else {
            self.failure.get_or_insert_with(|| {
                format!("pane {panel} did not report a header and scrolling body")
            });
        }
    }

    pub fn observe(
        &mut self,
        scroll: [(Point<Pixels>, usize); LANES],
        totals: Totals,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.failure.is_none(),
            "{}",
            self.failure.as_deref().unwrap_or_default()
        );
        anyhow::ensure!(
            self.latest_headers.iter().all(Option::is_some)
                && self.report.header_column_samples >= LANES
                && self.report.row_column_samples > 0
                && self.report.header_row_alignment_samples > 0
                && self.report.row_height_samples > 0,
            "stable terminal geometry did not observe all pane headers and any rows"
        );
        self.report.frames_checked += 1;
        if let Some(before) = self.previous_totals {
            let resize = totals.resize != before.resize;
            let scroll_step = totals.scroll != before.scroll;
            let reorder = totals.reorder != before.reorder;
            self.report.explicit_resize_frames += usize::from(resize);
            self.report.explicit_scroll_frames += usize::from(scroll_step);
            for lane in 0..LANES {
                let current_header = self.latest_headers[lane].unwrap();
                let previous_header = self.previous_headers[lane].unwrap();
                let (position, row) = scroll[lane];
                let (before_position, before_row) = self.previous_scroll.unwrap()[lane];
                // A resize may move panes; local scroll must never move their headers.
                if !resize {
                    anyhow::ensure!(
                        current_header == previous_header,
                        "pane {lane} header moved without an explicit width event"
                    );
                }
                // Row height stress may intentionally change which row intersects an
                // unchanged scroll position. Geometry events are registered separately.
                if !resize && !scroll_step {
                    anyhow::ensure!(
                        f32::from(position.y - before_position.y).abs() <= TOLERANCE
                            && f32::from(position.x - before_position.x).abs() <= TOLERANCE,
                        "pane {lane} offset drifted without a scroll or width event"
                    );
                    if !reorder && totals.geometry == before.geometry {
                        anyhow::ensure!(
                            row == before_row,
                            "pane {lane} top-row anchor changed on a text/color-only frame ({before_row} -> {row})"
                        );
                    }
                    self.report.anchor_comparisons += 1;
                }
            }
        }
        self.previous_headers = self.latest_headers;
        self.previous_scroll = Some(scroll);
        self.previous_totals = Some(totals);
        Ok(())
    }
}
