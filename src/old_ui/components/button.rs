use crate::old_ui::components::icon::themed_icon;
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
            base: div(),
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
        let mut button = self
            .base
            .id(self.id)
            .px(px(12.))
            .py(px(8.))
            .rounded(px(crate::old_ui::theme::tokens::radius::SM))
            .border_1()
            .cursor_pointer()
            .active(|style| style.scale(crate::old_ui::theme::tokens::motion::PRESS_SCALE))
            .child(self.label.unwrap_or_default());

        if let Some(on_click) = self.on_click {
            button = button.on_click(move |ev, window, cx| {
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
                crate::old_ui::animation::repeating_linear_motion(std::time::Duration::from_millis(900))
                    .with_property(gpui::AnimationProperty::rotation(
                        gpui::radians(0.0), gpui::radians(std::f32::consts::TAU),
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
            button = button.cursor_pointer();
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

pub fn secondary_button(
    colors: &crate::old_ui::theme::ThemeColors,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = colors.surface_hover;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .py(px(10.))
        .rounded(px(crate::old_ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface)
        .cursor_pointer()
        // hover 仅做即时颜色切换，无位移/缩放/阴影动效。
        .hover(move |style| style.bg(hover_bg))
        // Apple 风格按压反馈：整体轻微缩小。
        .active(|style| {
            style
                .scale(crate::old_ui::theme::tokens::motion::PRESS_SCALE)
                .opacity(0.9)
        })
        .child(
            div()
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(label.into()),
        )
}

pub fn ghost_button(
    colors: &crate::old_ui::theme::ThemeColors,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = colors.btn_ghost_hover_bg;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px(px(8.))
        .py(px(6.))
        .rounded(px(crate::old_ui::theme::tokens::radius::SM))
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .active(|style| {
            style
                .scale(crate::old_ui::theme::tokens::motion::PRESS_SCALE)
                .opacity(0.85)
        })
        .child(
            div()
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.text_secondary)
                .child(label.into()),
        )
}

pub fn primary_button(
    colors: &crate::old_ui::theme::ThemeColors,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = colors.accent_hover;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .py(px(10.))
        .rounded(px(crate::old_ui::theme::tokens::radius::SM))
        .bg(colors.accent)
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .active(|style| {
            style
                .scale(crate::old_ui::theme::tokens::motion::PRESS_SCALE)
                .opacity(0.92)
        })
        .child(
            div()
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.btn_primary_text)
                .child(label.into()),
        )
}
