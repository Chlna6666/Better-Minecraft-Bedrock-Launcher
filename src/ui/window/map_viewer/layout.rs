use gpui::{Bounds, Pixels, point, px, size};

pub const IDE_ACTIVITY_WIDTH: f32 = 48.0;
pub const IDE_DOCUMENT_HEIGHT: f32 = 36.0;
/// 3 × 36 px commands and a separated 17 px gutter. Kept in sync with the
/// overflow menu's anchor; only Windows draws its caption inside the strip.
pub const IDE_CAPTION_WIDTH: f32 = if cfg!(windows) { 125.0 } else { 0.0 };
pub const IDE_COMMAND_HEIGHT: f32 = 40.0;
pub const IDE_TOP_BAR_HEIGHT: f32 = IDE_DOCUMENT_HEIGHT + IDE_COMMAND_HEIGHT;
pub const TOOLS_INSPECTOR_WIDTH: f32 = 300.0;
pub const TOOLS_INSPECTOR_COMPACT_HEIGHT: f32 = 232.0;
pub const TOOLS_INSPECTOR_COMPACT_WIDTH: f32 = 760.0;
pub const IDE_LEFT_DOCK_WIDTH: f32 = 224.0;
pub const IDE_SPLITTER_WIDTH: f32 = 6.0;
pub const IDE_DIVIDER_WIDTH: f32 = 1.0;
pub const IDE_STATUS_BAR_HEIGHT: f32 = 30.0;

pub const CHROME_ELEVATED_ALPHA: f32 = 0.55; // buttons / badges / input fields
pub const CHROME_HAIRLINE_ALPHA: f32 = 0.16; // all dividers / borders
pub const CHROME_ICON_SIZE: f32 = 18.0;
pub const CHROME_TOOLBAR_ICON_SIZE: f32 = 16.0;
pub const CHROME_TAB_ICON_SIZE: f32 = 14.0;
pub const CHROME_SECTION_GAP: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TopToolbarLayout {
    pub title_width: f32,
    pub show_modes: bool,
    pub show_y_controls: bool,
    pub show_zoom_controls: bool,
    pub overflow_count: usize,
}

#[must_use]
pub fn top_toolbar_layout(window_width: f32) -> TopToolbarLayout {
    TopToolbarLayout {
        title_width: if window_width < 1_080.0 { 144.0 } else { 184.0 },
        show_modes: window_width >= 1_040.0,
        show_y_controls: window_width >= 920.0,
        show_zoom_controls: window_width >= 920.0,
        overflow_count: toolbar_overflow_count(window_width),
    }
}

#[must_use]
pub fn toolbar_overflow_count(window_width: f32) -> usize {
    let mut count = 0;
    if window_width < 1_040.0 {
        count += 5;
    }
    if window_width < 920.0 {
        count += 2;
        count += 2;
    }
    count
}

#[must_use]
pub fn center_stage_rect(
    window_width: f32,
    window_height: f32,
    left_open: bool,
    right_open: bool,
    right_width: f32,
    tools_inspector_open: bool,
    bottom_open: bool,
    bottom_height: f32,
    min_center_width: f32,
    min_center_height: f32,
) -> Bounds<Pixels> {
    let left = IDE_ACTIVITY_WIDTH + if left_open {
        IDE_LEFT_DOCK_WIDTH + IDE_DIVIDER_WIDTH
    } else {
        0.0
    };

    let mut width = window_width - left;
    let compact_inspector = tools_inspector_open && window_width <= TOOLS_INSPECTOR_COMPACT_WIDTH;
    if right_open {
        width -= right_width + IDE_SPLITTER_WIDTH;
    } else if tools_inspector_open && !compact_inspector {
        width -= TOOLS_INSPECTOR_WIDTH + IDE_DIVIDER_WIDTH;
    }
    let mut height = window_height - IDE_TOP_BAR_HEIGHT - IDE_STATUS_BAR_HEIGHT;
    if bottom_open {
        height -= bottom_height + IDE_SPLITTER_WIDTH;
    } else if compact_inspector {
        height -= TOOLS_INSPECTOR_COMPACT_HEIGHT + IDE_DIVIDER_WIDTH;
    }

    Bounds::new(
        point(px(left), px(IDE_TOP_BAR_HEIGHT)),
        size(
            px(width.max(min_center_width)),
            px(height.max(min_center_height)),
        ),
    )
}

#[must_use]
#[cfg_attr(not(test), allow(dead_code))]
pub fn hud_stack_rects(
    viewport_width: f32,
    _viewport_height: f32,
    ruler_visible: bool,
) -> (Option<Bounds<Pixels>>, Bounds<Pixels>) {
    let right = 16.0;
    let top = 16.0;
    let gap = 8.0;
    let ruler_size = size(px(128.0), px(24.0));
    let coord_size = size(px(190.0), px(34.0));
    let coord_origin = point(
        px((viewport_width - right - coord_size.width / px(1.0)).max(0.0)),
        px(top
            + if ruler_visible {
                ruler_size.height / px(1.0) + gap
            } else {
                0.0
            }),
    );
    let coord = Bounds::new(coord_origin, coord_size);
    let ruler = ruler_visible.then(|| {
        Bounds::new(
            point(
                px((viewport_width - right - ruler_size.width / px(1.0)).max(0.0)),
                px(top),
            ),
            ruler_size,
        )
    });
    (ruler, coord)
}
