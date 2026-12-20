use crate::{Bounds, Hsla, Pixels, TextBackgroundPadding, Window, fill, px};

use super::DecorationRun;

pub(super) fn paint_text_background(
    window: &mut Window,
    mut bounds: Bounds<Pixels>,
    background_color: Hsla,
    background_corner_radius: Option<Pixels>,
    background_padding: Option<TextBackgroundPadding>,
    line_height: Pixels,
    text_height: Pixels,
) {
    if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
        return;
    }

    if let Some(background_padding) = background_padding {
        let height = (text_height + background_padding.top + background_padding.bottom)
            .min(line_height)
            .max(px(0.));
        if height <= px(0.) {
            return;
        }

        bounds.origin.x -= background_padding.left;
        bounds.origin.y += (line_height - height) / 2.;
        bounds.size.width += background_padding.left + background_padding.right;
        bounds.size.height = height;
    }

    if bounds.size.width <= px(0.) {
        return;
    }

    window.paint_quad(
        fill(bounds, background_color).corner_radii(background_corner_radius.unwrap_or(px(0.))),
    );
}

pub(super) fn max_background_padding(decoration_runs: &[DecorationRun]) -> TextBackgroundPadding {
    let mut max_padding = TextBackgroundPadding::default();
    for run in decoration_runs {
        if let Some(padding) = run.background_padding {
            max_padding.top = max_padding.top.max(padding.top);
            max_padding.right = max_padding.right.max(padding.right);
            max_padding.bottom = max_padding.bottom.max(padding.bottom);
            max_padding.left = max_padding.left.max(padding.left);
        }
    }
    max_padding
}
