use crate::ui::{state::theme::ThemeState, theme::tokens::radius};
use gpui::*;
use std::time::Duration;

const ENTER_DURATION: Duration = Duration::from_millis(125);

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
        let colors = cx.try_global::<ThemeState>().map_or_else(
            || crate::ui::theme::ThemeColors::new(0., None),
            |theme| theme.colors(window.animation_time()),
        );
        let indicator = match self.status {
            TooltipStatus::Neutral => None,
            TooltipStatus::Info => Some(colors.stat_blue_text),
            TooltipStatus::Success => Some(colors.stat_green_text),
            TooltipStatus::Warning => Some(colors.stat_orange_text),
            TooltipStatus::Error => Some(colors.danger),
            TooltipStatus::Disabled => Some(colors.text_muted),
        };

        let label = div()
            .max_w((window.viewport_size().width - px(16.)).clamp(px(0.), px(320.)))
            .px(px(10.))
            .py(px(6.))
            .flex()
            .items_start()
            .gap(px(8.))
            .rounded(px(radius::SM))
            .border_1()
            .border_color(colors.border)
            .bg(colors.paper)
            .shadow(vec![BoxShadow {
                color: rgba(0x0b17351a).into(),
                offset: point(px(0.), px(3.)),
                blur_radius: px(12.),
                spread_radius: px(0.),
            }])
            .children(indicator.map(|color| {
                div()
                    .size(px(6.))
                    .mt(px(6.))
                    .flex_none()
                    .rounded_full()
                    .bg(color)
            }))
            .child(
                div()
                    .min_w(px(0.))
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .line_clamp(6)
                    .text_color(colors.text_primary)
                    .child(self.text.clone()),
            );

        // The dwell belongs to GPUI. Once a toolbar is active the next label
        // replaces the previous one at full opacity without a second delay.
        let id = cx.entity_id();
        if window.tooltip_is_instant(id) || crate::core::ui_prefs::reduced_motion() {
            return label.into_any_element();
        }
        label
            .with_visual_animation(
                ("tooltip-enter", id),
                crate::ui::animation::ease_out_cubic_motion(ENTER_DURATION)
                    .with_property(AnimationProperty::opacity(0.18, 1.0)),
            )
            .expect("opacity is a declared presentation property")
            .into_any_element()
    }
}
