use gpui::{CursorStyle, Div, Hsla, InteractiveElement, ParentElement, Pixels, Styled, div, px};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SplitPaneAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug)]
pub struct SplitPaneLimits {
    pub min: f32,
    pub max: f32,
}

impl SplitPaneLimits {
    #[must_use]
    pub const fn new(min: f32, max: f32) -> Self {
        Self { min, max }
    }

    #[must_use]
    pub fn clamp(self, value: f32) -> f32 {
        value.clamp(self.min, self.max.max(self.min))
    }
}

#[must_use]
pub fn clamp_split_size(value: f32, limits: SplitPaneLimits, available: f32) -> f32 {
    let max = limits.max.min(available.max(limits.min));
    value.clamp(limits.min, max.max(limits.min))
}

#[must_use]
pub fn split_handle(axis: SplitPaneAxis, color: Hsla) -> Div {
    let handle = match axis {
        SplitPaneAxis::Horizontal => div().w(px(6.0)).h_full().cursor(CursorStyle::ResizeColumn),
        SplitPaneAxis::Vertical => div().w_full().h(px(6.0)).cursor(CursorStyle::ResizeRow),
    };
    handle
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .hover(|style| style.bg(color))
        .child(splitter_line(axis, color))
}

#[must_use]
pub fn splitter_line(axis: SplitPaneAxis, color: Hsla) -> Div {
    match axis {
        SplitPaneAxis::Horizontal => div().w(px(1.0)).h_full().flex_none().bg(color),
        SplitPaneAxis::Vertical => div().w_full().h(px(1.0)).flex_none().bg(color),
    }
}

#[allow(dead_code)]
#[must_use]
pub fn pixels_to_f32(value: Pixels) -> f32 {
    value / px(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_split_size_respects_available_width() {
        let limits = SplitPaneLimits::new(300.0, 900.0);
        assert_eq!(clamp_split_size(700.0, limits, 500.0), 500.0);
        assert_eq!(clamp_split_size(120.0, limits, 500.0), 300.0);
    }
}
