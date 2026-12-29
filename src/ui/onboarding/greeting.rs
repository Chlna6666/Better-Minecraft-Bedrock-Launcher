//! A single short entrance, separate from the interactive part of onboarding.
//! Text and logo motion are retained; only the ink element samples its short drawing track.
mod lettering;

use std::time::{Duration, Instant};

use gpui::*;

use crate::{
    i18n::Locale,
    ui::{animation, theme::ThemeColors},
};

const INK_DELAY_MS: u64 = 70;
const INK_TIME_MS: u64 = 1_650;
const DURATION: Duration = Duration::from_millis(INK_DELAY_MS + INK_TIME_MS);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Neutral,
    Filling(Instant),
    Settled,
}

impl Phase {
    fn sample(self, now: Instant, mounted: Instant) -> Self {
        match self {
            Self::Neutral if now > mounted => Self::Filling(now),
            Self::Filling(start) if now.saturating_duration_since(start) >= DURATION => {
                Self::Settled
            }
            other => other,
        }
    }
}

/// GPUI starts retained tracks at the beginning of a platform frame, *before*
/// the launcher has finished preparing that frame. Present an empty, fixed-size ink box
/// first so cold-start work cannot consume the first half of the ink sweep.
/// Exactly one extra UI frame arms the entrance.
pub(super) fn phase(
    window: &mut Window,
    mounted: Option<Instant>,
    preview: bool,
    generation: usize,
) -> Phase {
    let Some(mounted) = mounted else {
        return Phase::Settled;
    };
    let prefix = if preview {
        "guide-preview-ink"
    } else {
        "guide-live-ink"
    };
    window.with_global_id((prefix, generation).into(), |id, window| {
        window.with_element_state::<Phase, _>(id, |previous, window| {
            let current = if crate::core::ui_prefs::reduced_motion() {
                Phase::Settled
            } else if let Some(phase) = previous {
                phase.sample(window.animation_time(), mounted)
            } else {
                window.request_animation_frame();
                Phase::Neutral
            };
            (current, current)
        })
    })
}

pub(super) fn mark(logo: Div, opening: Phase) -> AnyElement {
    if opening == Phase::Settled {
        return logo.into_any_element();
    }
    logo.with_visual_animation(
        "guide-welcome-mark",
        animation::ease_out_cubic_motion(Duration::from_millis(300)).with_property(
            AnimationProperty::scale_opacity(0.8, 1., 0.45, 1., TransformOrigin::new(0.5, 0.5)),
        ),
    )
    .expect("logo has one centered scale and opacity track")
    .into_any_element()
}

#[derive(IntoElement)]
struct Pen {
    lettering: &'static lettering::Lettering,
    height: f32,
    color: Hsla,
    progress: f32,
}

impl RenderOnce for Pen {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                self.lettering
                    .paint(bounds, self.progress, self.color, window, cx)
            },
        )
        .w(px(self.height * self.lettering.aspect_ratio()))
        .h(px(self.height))
        .flex_none()
    }
}

pub(super) fn ink(
    c: ThemeColors,
    locale: Locale,
    label: SharedString,
    size: f32,
    opening: Phase,
) -> AnyElement {
    let Some(lettering) = lettering::for_locale(locale) else {
        // Japanese and Korean keep their localized labels, with no inactive underlay.
        return div()
            .text_size(px(size))
            .line_height(relative(1.12))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c.text_primary)
            .child(label)
            .into_any_element();
    };
    let mut pen = Pen {
        lettering,
        height: size * 1.27,
        color: c.text_primary,
        progress: 0.,
    };
    if crate::core::ui_prefs::reduced_motion() {
        pen.progress = 1.;
        return pen.into_any_element();
    }
    if opening == Phase::Neutral {
        return pen.into_any_element();
    }
    // A language change mounts a fresh track for that word. Theme changes only change
    // the color. The constant box keeps everything below it still, even at progress zero.
    pen.with_animation(
        ("welcome-handwriting", locale as usize),
        animation::motion(
            Duration::from_millis(INK_TIME_MS),
            Easing::CubicBezier {
                x1: 0.24,
                y1: 0.12,
                x2: 0.58,
                y2: 0.94,
            },
        )
        .delay(Duration::from_millis(INK_DELAY_MS))
        .fill_mode(FillMode::Both),
        |mut pen, progress| {
            pen.progress = progress;
            pen
        },
    )
    .into_any_element()
}

pub(super) fn line(
    text: Div,
    id: &'static str,
    delay_ms: u64,
    rise: f32,
    opening: Phase,
) -> AnyElement {
    if opening == Phase::Settled {
        return text.into_any_element();
    }
    text.with_visual_animation(
        id,
        animation::ease_out_cubic_motion(Duration::from_millis(280))
            .delay(Duration::from_millis(delay_ms))
            .fill_mode(FillMode::Both)
            .with_property(AnimationProperty::translation_opacity(
                point(px(0.), px(rise)),
                Point::default(),
                0.45,
                1.,
            )),
    )
    .expect("copy uses a single translation and opacity track")
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn preparation_time_does_not_spend_the_sweep_or_restart_it() {
        let mounted = Instant::now();
        let presented = mounted + Duration::from_secs(2);
        let neutral = Phase::Neutral.sample(mounted, mounted);
        assert_eq!(neutral, Phase::Neutral);
        let active = neutral.sample(presented, mounted);
        assert_eq!(active, Phase::Filling(presented));
        assert_eq!(active.sample(presented + DURATION / 2, mounted), active);
        let end = active.sample(presented + DURATION, mounted);
        assert_eq!(end, Phase::Settled);
        assert_eq!(end.sample(presented + DURATION * 2, mounted), end);
    }
}
