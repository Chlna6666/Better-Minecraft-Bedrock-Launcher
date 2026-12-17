use super::*;
use std::path::PathBuf;

pub(super) const MANAGE_LIST_THUMBNAIL_RADIUS_PX: f32 = 5.0;

pub(super) fn rounded_manage_thumbnail(
    colors: &ThemeColors,
    image_path: &SharedString,
    placeholder_icon: SharedString,
    background: Hsla,
) -> AnyElement {
    let radius = px(MANAGE_LIST_THUMBNAIL_RADIUS_PX);
    let ink = colors.text_secondary;
    img(PathBuf::from(image_path.as_ref()))
        .size(px(32.))
        .flex_none()
        .rounded(radius)
        .object_fit(ObjectFit::Cover)
        .render_to_bounds()
        .with_fallback(move || {
            center()
                .size(px(32.))
                .rounded(radius)
                .bg(background)
                .child(
                    svg()
                        .path(placeholder_icon.clone())
                        .size(px(16.))
                        .text_color(ink),
                )
                .into_any_element()
        })
        .into_any_element()
}

pub(super) fn placeholder(c: &ThemeColors, icon: &'static str) -> AnyElement {
    center()
        .size(px(32.))
        .flex_none()
        .child(crate::ui::components::icon::themed_icon(
            icon,
            17.,
            c.text_secondary,
        ))
        .into_any_element()
}
