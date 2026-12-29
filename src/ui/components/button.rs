use gpui::FluentBuilder as _;
use crate::ui::components::icon::themed_icon;
use crate::ui::theme::{ThemeColors, tokens::font};
use gpui::{
    App, ClickEvent, ElementId, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use std::rc::Rc;

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    base: gpui::Div,
    label: Option<SharedString>,
    on_click: Option<Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            // Declare defaults before callers apply style refinements. Render
            // must not silently restore an old border or overwrite their size.
            base: div()
                .h(px(36.))
                .px(px(12.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(font::SUBHEAD)),
            label: None,
            on_click: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.base.style()
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut button = self.base.id(self.id).child(self.label.unwrap_or_default());

        if let Some(on_click) = self.on_click {
            button = button
                .tab_index(0)
                .cursor_pointer()
                .focus_visible(|style| style.underline())
                .active(|style| style.opacity(0.90))
                .on_click(move |ev, window, cx| {
                    (on_click)(ev, window, cx);
                });
        }

        button
    }
}

#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    base: gpui::Div,
    icon_path: &'static str,
    icon_size: f32,
    spinning: bool,
    icon_color: Option<gpui::Hsla>,
    hover_fill: Option<gpui::Hsla>,
    label: Option<SharedString>,
    disabled: bool,
    on_click: Option<Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, icon_path: &'static str) -> Self {
        Self {
            id: id.into(),
            base: div(),
            icon_path,
            icon_size: 18.0,
            spinning: false,
            icon_color: None,
            hover_fill: None,
            label: None,
            disabled: false,
            on_click: None,
        }
    }

    pub fn icon_size(mut self, icon_size: f32) -> Self {
        self.icon_size = icon_size;
        self
    }

    pub fn spinning(mut self, spinning: bool) -> Self {
        self.spinning = spinning;
        self
    }

    pub(crate) fn hover_fill(mut self, color: gpui::Hsla) -> Self {
        self.hover_fill = Some(color);
        self
    }

    pub fn icon_color(mut self, icon_color: gpui::Hsla) -> Self {
        self.icon_color = Some(icon_color);
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Styled for IconButton {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.base.style()
    }
}

impl RenderOnce for IconButton {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let icon_color = self.icon_color.unwrap_or(gpui::transparent_black());
        use gpui::AnimationExt as _;
        let icon = themed_icon(self.icon_path, self.icon_size, icon_color);
        let icon = if self.spinning && !crate::core::ui_prefs::reduced_motion() {
            icon.with_visual_animation(
                "icon-button-spin",
                crate::ui::animation::repeating_linear_motion(std::time::Duration::from_millis(
                    900,
                ))
                .with_property(gpui::AnimationProperty::rotation(
                    gpui::radians(0.0),
                    gpui::radians(std::f32::consts::TAU),
                )),
            )
            .expect("icon rotation is a visual property")
            .into_any_element()
        } else {
            icon.into_any_element()
        };
        let mut button = self
            .base
            .id(self.id)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(icon);

        if self.disabled {
            button = button.opacity(0.45);
        } else {
            button = button
                .tab_index(0)
                .focus_visible(|s| s.bg(icon_color.alpha(0.15)))
                .cursor_pointer();
            if let Some(color) = self.hover_fill {
                button = button.hover(move |style| style.bg(color));
            }
        }

        if let Some(label) = self.label {
            button = button.child(label);
        }

        if let Some(on_click) = self.on_click.filter(|_| !self.disabled) {
            button = button.on_click(move |event, window, cx| {
                (on_click)(event, window, cx);
            });
        }

        button
    }
}

/// Shared keyboard, pointer and focus behavior for commands and selectable rows.
pub fn selectable(colors: &ThemeColors, id: impl Into<ElementId>) -> gpui::Stateful<gpui::Div> {
    let (hover, focus) = (colors.surface_hover, colors.accent_text);
    div()
        .id(id)
        .tab_index(0)
        .cursor_pointer()
        .text_color(colors.text_primary)
        .hover(move |s| s.bg(hover))
        .focus_visible(move |s| s.border_color(focus).text_color(focus).underline())
        .active(|s| s.opacity(0.83))
}

pub fn command(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    primary: bool,
) -> gpui::Stateful<gpui::Div> {
    command_with_hover(colors, id, primary, None)
}

pub(crate) fn tinted_action(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
) -> gpui::Stateful<gpui::Div> {
    let hover = colors.accent_wash.blend(colors.accent.alpha(0.12));
    command_with_hover(colors, id, false, Some(hover))
        .bg(colors.accent_wash)
        .border_color(gpui::transparent_black())
        .text_color(colors.accent_text)
}

pub(crate) fn command_with_hover(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    primary: bool,
    hover_override: Option<gpui::Hsla>,
) -> gpui::Stateful<gpui::Div> {
    let (fill, hover, ink) = if primary {
        (colors.accent, colors.accent_hover, colors.btn_primary_text)
    } else {
        (colors.surface, colors.surface_hover, colors.text_primary)
    };
    let focus = if primary { ink } else { colors.accent_text };
    command_geometry().id(id)
        .tab_index(0)
        .cursor_pointer()
        .bg(fill)
        .text_color(ink)
        .hover(move |s| s.bg(hover_override.unwrap_or(hover)))
        .focus_visible(move |s| s.border_color(focus))
        .active(|style| style.opacity(0.92))
}

fn command_geometry() -> gpui::Div {
    div().flex_none().flex().items_center().justify_center().gap(px(7.))
        .h(px(36.)).px(px(12.)).rounded(px(10.))
        .border_1().border_color(gpui::transparent_black())
        .text_size(px(font::SUBHEAD)).font_weight(gpui::FontWeight::MEDIUM)
        .whitespace_nowrap()
}

pub(crate) fn disabled_command(colors: &ThemeColors, label: impl Into<SharedString>, primary: bool, ghost: bool) -> gpui::Div {
    command_geometry().when(ghost, |s| s.px(px(8.)))
        .bg(if ghost { gpui::transparent_black() } else if primary { colors.accent } else { colors.surface })
        .text_color(if primary { colors.btn_primary_text } else { colors.text_primary })
        .opacity(0.45).child(label.into())
}

pub fn icon_action(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    path: &'static str,
) -> gpui::Stateful<gpui::Div> {
    icon_action_with_hover(colors, id, path, None)
}

pub(crate) fn icon_action_with_hover(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    path: &'static str,
    hover: Option<gpui::Hsla>,
) -> gpui::Stateful<gpui::Div> {
    command_with_hover(colors, id, false, hover)
        .w(px(36.))
        .px(px(0.))
        .bg(gpui::transparent_black())
        .child(themed_icon(path, 17., colors.text_primary))
}

pub fn secondary_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    command(colors, id, false).child(label.into())
}

pub(crate) fn ghost_control(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
) -> gpui::Stateful<gpui::Div> {
    command(colors, id, false)
        .bg(gpui::transparent_black())
        .border_color(gpui::transparent_black())
        .px(px(8.))
}

/// A labeled back control with the same hit target as the catalog toolbar.
pub(crate) fn back_link(
    colors: &ThemeColors,
    id: &'static str,
    label: SharedString,
) -> gpui::Stateful<gpui::Div> {
    ghost_control(colors, id)
        .px(px(9.))
        .text_color(colors.text_secondary)
        .child(themed_icon(lucide_gpui::icon!(chevron_left), 14., colors.text_secondary)
            .debug_selector(|| format!("{id}-icon")))
        .child(div().debug_selector(|| format!("{id}-label")).child(label))
}

pub fn ghost_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    ghost_control(colors, id).child(label.into())
}

pub fn primary_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    command(colors, id, true).child(label.into())
}

/// Destructive variant of the shared primary command. Install its hover style once.
pub fn danger_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let danger = ThemeColors {
        accent: colors.danger,
        btn_primary_text: if colors.paper.l > 0.5 {
            gpui::Hsla::white()
        } else {
            colors.paper
        },
        ..*colors
    };
    command_with_hover(&danger, id, true, Some(colors.danger.opacity(0.84))).child(label.into())
}
