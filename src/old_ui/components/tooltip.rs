use crate::old_ui::{
    state::theme::ThemeState,
    theme::{DarkColors, LightColors, lerp_theme_colors, tokens::radius},
};
use gpui::*;

/// Controls the semantic indicator while keeping tooltip text on a readable surface.
#[allow(
    dead_code,
    reason = "Shared API for callers that provide semantic or disabled help"
)]
#[derive(Clone, Copy, Default)]
pub enum TooltipStatus {
    #[default]
    Neutral,
    Info,
    Success,
    Warning,
    Error,
    Disabled,
}

/// A text tooltip using GPUI's native hover timing and positioning.
#[derive(Clone)]
pub struct Tooltip {
    text: SharedString,
    status: TooltipStatus,
}

impl Tooltip {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            status: TooltipStatus::Neutral,
        }
    }

    pub fn with_status(mut self, status: TooltipStatus) -> Self {
        self.status = status;
        self
    }

    /// The trigger must have a stable element ID for GPUI's hover state.
    pub fn attach<E: StatefulInteractiveElement>(self, trigger: E) -> E {
        trigger.tooltip(move |_, cx| cx.new(|_| self.clone()).into())
    }
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let light = LightColors::theme();
        let colors = cx.try_global::<ThemeState>().map_or(light, |theme| {
            lerp_theme_colors(
                &light,
                &DarkColors::theme(),
                theme.factor(window.animation_time()),
                theme.accent,
            )
        });
        let indicator = match self.status {
            TooltipStatus::Neutral => None,
            TooltipStatus::Info => Some(colors.stat_blue_text),
            TooltipStatus::Success => Some(colors.stat_green_text),
            TooltipStatus::Warning => Some(colors.stat_orange_text),
            TooltipStatus::Error => Some(colors.danger),
            TooltipStatus::Disabled => Some(colors.text_muted),
        };

        div()
            .max_w((window.viewport_size().width - px(16.)).clamp(px(0.), px(320.)))
            .px(px(10.))
            .py(px(6.))
            .flex()
            .items_start()
            .gap(px(8.))
            .rounded(px(radius::SM))
            .border_1()
            .border_color(colors.border)
            .bg(Hsla {
                a: 1.0,
                ..colors.surface
            })
            .shadow_md()
            .children(indicator.map(|color| {
                div()
                    .size(px(6.))
                    .mt(px(5.))
                    .flex_none()
                    .rounded_full()
                    .bg(color)
            }))
            .child(
                div()
                    .min_w(px(0.))
                    .text_size(px(12.))
                    .text_color(colors.text_primary)
                    .child(self.text.clone()),
            )
    }
}
