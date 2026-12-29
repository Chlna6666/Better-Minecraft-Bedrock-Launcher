use crate::ui::theme::{ThemeColors, tokens::radius};
use gpui::{
    Animation, AnimationExt as _, AnimationProperty, AnimationSpec, App, BoxShadow,
    Div, Easing, FillMode, FontWeight, Hsla, IntoElement, ParentElement, Pixels, Point, RenderOnce,
    SharedString, Styled, Window, div, h_stack, point, px,
};

pub const PAGE_INSET_X: Pixels = px(16.);
pub const PAGE_INSET_TOP: Pixels = px(72.);
pub const PAGE_INSET_BOTTOM: Pixels = px(16.);
pub const PAGE_MAX_WIDTH: Pixels = px(1160.);
pub const SPLIT_PAGE_SIDEBAR_WIDTH: Pixels = px(274.);
pub const SPLIT_PAGE_GAP: Pixels = px(12.);

/// A narrow header moves navigation below the window utilities, per the HTML breakpoint.
pub fn compact_chrome_extra(width: Pixels) -> Pixels {
    if width <= px(760.) { px(37.) } else { px(0.) }
}

pub fn card_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: Hsla::black().alpha(0.12),
        blur_radius: px(18.),
        spread_radius: px(-3.),
        offset: point(px(0.), px(6.)),
    }]
}

pub(crate) fn page_title(title: SharedString) -> Div {
    div().h(px(38.)).min_w(px(0.)).flex().items_center()
        .text_size(px(24.)).line_height(px(31.)).font_weight(FontWeight::BOLD).child(title)
}

/// A short entrance for the heading only. Keep the rail and content geometry,
/// focus, and clipping in place; subsequent routes replace this visual track.
pub(crate) const ROUTE_HEADING_DURATION: std::time::Duration = std::time::Duration::from_millis(220);

#[derive(IntoElement)]
pub(crate) struct RouteHeading(pub SharedString);

impl RenderOnce for RouteHeading {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let title = page_title(self.0);
        if crate::core::ui_prefs::reduced_motion() {
            return title.into_any_element();
        }
        let Some((sequence, anchor, activation)) = cx
            .try_global::<crate::ui::main_window::AppChromeState>()
            .and_then(|chrome| chrome.heading_motion)
            .filter(|(_, anchor, _)| window.animation_time().saturating_duration_since(*anchor) < ROUTE_HEADING_DURATION)
        else {
            return title.into_any_element();
        };
        let elapsed = activation.saturating_duration_since(anchor);
        let remaining = ROUTE_HEADING_DURATION.saturating_sub(elapsed);
        let initial = crate::ui::animation::eased_progress(activation, anchor, ROUTE_HEADING_DURATION);
        title
            .with_visual_animation(
                ("route-heading-entrance", sequence),
                Animation::from_spec(
                    AnimationSpec::new(remaining)
                        .ease(Easing::OutCubic)
                        .fill_mode(FillMode::Both),
                )
                .with_property(AnimationProperty::translation_opacity(
                    point(px(0.), px(6. * (1. - initial))),
                    Point::default(),
                    0.52 + 0.48 * initial,
                    1.,
                )),
            )
            .expect("heading has a presentation-only animation property")
            .into_any_element()
    }
}

pub fn page_frame(content: impl IntoElement) -> Div {
    div()
        .absolute()
        .left(PAGE_INSET_X)
        .right(PAGE_INSET_X)
        .top(PAGE_INSET_TOP)
        .bottom(PAGE_INSET_BOTTOM)
        .min_h(px(0.))
        .min_w(px(0.))
        .flex()
        .justify_center()
        .child(
            div()
                .size_full()
                .max_w(PAGE_MAX_WIDTH)
                .min_w(px(0.))
                .child(content),
        )
}

/// Full-window desktop workspaces share page chrome and insets without the
/// settings form's max-width constraint.
pub fn workspace_frame(content: impl IntoElement) -> Div {
    div().absolute().left(PAGE_INSET_X).right(PAGE_INSET_X)
        .top(PAGE_INSET_TOP).bottom(PAGE_INSET_BOTTOM)
        .min_w(px(0.)).min_h(px(0.)).child(div().size_full().child(content))
}

pub fn split_page(sidebar: impl IntoElement, content: impl IntoElement) -> Div {
    h_stack()
        .size_full()
        .gap(SPLIT_PAGE_GAP)
        .child(content)
        .child(sidebar)
}

pub fn split_sidebar_panel(colors: &ThemeColors) -> Div {
    page_panel(colors)
        .w(SPLIT_PAGE_SIDEBAR_WIDTH)
        .h_full()
        .flex_none()
}

pub fn page_panel(colors: &ThemeColors) -> Div {
    div()
        .relative()
        .rounded(px(radius::LG))
        .border_1()
        .border_color(colors.border)
        .bg(colors.paper)
        .text_color(colors.text_primary)
        .overflow_hidden()
}

/// Standard compact detail heading, used in Settings and independent detail windows.
pub(crate) fn detail_title(title: SharedString) -> Div {
    div()
        .min_w(px(0.))
        .text_size(px(17.))
        .line_height(px(23.))
        .font_weight(FontWeight::SEMIBOLD)
        .truncate()
        .child(title)
}

/// The same grouped preference layout used by the new Settings detail pages.
pub(crate) fn preference_group_stack() -> Div {
    gpui::v_stack().w_full().min_w(px(0.)).gap(px(25.))
}

pub(crate) fn preference_group(title: SharedString, content: impl IntoElement) -> Div {
    gpui::v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(11.))
        .child(
            div()
                .text_size(px(17.))
                .line_height(px(25.5))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(content)
}

pub(crate) fn preference_surface(c: &ThemeColors) -> Div {
    gpui::v_stack()
        .w_full()
        .min_w(px(0.))
        .rounded(px(radius::LG))
        .border_1()
        .border_color(c.border)
        .bg(c.paper)
        .overflow_hidden()
}

/// Standard row geometry; dense read-only tables may override the minimum height.
pub(crate) fn preference_row(c: &ThemeColors, divided: bool) -> Div {
    use gpui::prelude::FluentBuilder as _;
    h_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .min_h(px(61.))
        .px(px(19.))
        .py(px(13.))
        .gap(px(12.))
        .flex_wrap()
        .items_center()
        .justify_between()
        .text_color(c.text_primary)
        .text_size(px(14.))
        .font_weight(FontWeight::NORMAL)
        .when(divided, |row| row.border_t_1().border_color(c.border))
}

pub fn split_content_panel(colors: &ThemeColors) -> Div {
    page_panel(colors)
        .flex_1()
        .h_full()
        .min_h(px(0.))
        .min_w(px(0.))
        .flex()
        .flex_col()
}

pub fn inner_well(colors: &ThemeColors) -> Div {
    div()
        .rounded(px(radius::SM))
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_preference_geometry_preserves_settings_rows_and_semantic_surface() {
        for c in [ThemeColors::new(0., None), ThemeColors::new(1., None)] {
            let mut first = preference_row(&c, false);
            let mut next = preference_row(&c, true);
            // Keep the Settings geometry while allowing diagnostic rows to be denser.
            assert_eq!(first.style().min_size.height, Some(px(61.).into()));
            assert_eq!(first.style().padding.left, Some(px(19.).into()));
            assert!(first.style().border_widths.top.is_none());
            assert_eq!(next.style().border_widths.top, Some(px(1.).into()));
            let mut surface = preference_surface(&c);
            assert_eq!(surface.style().background, Some(c.paper.into()));
        }
    }

    #[test]
    fn content_clears_the_top_navigation() {
        assert_eq!(px(972.) - PAGE_INSET_X * 2., px(940.));
        assert_eq!(PAGE_INSET_TOP, px(72.));
        assert_eq!(PAGE_INSET_BOTTOM, px(16.));
    }

    #[test]
    fn desktop_instance_workspace_width() {
        assert_eq!(
            px(940.) - SPLIT_PAGE_SIDEBAR_WIDTH - SPLIT_PAGE_GAP,
            px(654.)
        );
    }
}
