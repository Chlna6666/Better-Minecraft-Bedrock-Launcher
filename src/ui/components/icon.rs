use gpui::*;

pub fn themed_icon(path: &'static str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(path)
        .size(px(size))
        .text_color(color)
        .flex_none()
}

pub(crate) fn filled_play(size: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let p = |x: f32, y: f32| {
                point(
                    bounds.origin.x + bounds.size.width * x,
                    bounds.origin.y + bounds.size.height * y,
                )
            };
            let mut triangle = PathBuilder::fill();
            triangle.move_to(p(0.28, 0.14));
            triangle.line_to(p(0.83, 0.46));
            triangle.curve_to(p(0.83, 0.54), p(0.89, 0.50));
            triangle.line_to(p(0.28, 0.86));
            triangle.curve_to(p(0.20, 0.81), p(0.20, 0.89));
            triangle.line_to(p(0.20, 0.19));
            triangle.curve_to(p(0.28, 0.14), p(0.20, 0.11));
            triangle.close();
            if let Ok(path) = triangle.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
    .flex_none()
}
