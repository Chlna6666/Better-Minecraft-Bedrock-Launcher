//! A single short entrance, separate from the interactive part of onboarding.
//! All motion is retained by GPUI. No timers, per-character layout or input gate.
use std::time::{Duration, Instant};

use gpui::*;

use crate::ui::{animation, theme::ThemeColors};

const INK_DELAY_MS: u64 = 190;
const INK_TIME_MS: u64 = 740;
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
/// the launcher has finished preparing that frame. Present the neutral word
/// first so cold-start work cannot consume the first half of the ink sweep.
/// Exactly one extra UI frame arms it; subsequent sampling stays on the renderer.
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

pub(super) fn ink(c: ThemeColors, label: SharedString, size: f32, opening: Phase) -> AnyElement {
    // Only the original run sizes the layout. Its overlay shares the same font,
    // baseline and exact bounds, regardless of the language or pixel density.
    let word = div()
        .relative()
        .whitespace_nowrap()
        .text_size(px(size))
        .line_height(relative(1.12))
        .font_weight(FontWeight::SEMIBOLD);
    if opening == Phase::Settled {
        return word
            .text_color(c.accent_text)
            .child(label)
            .into_any_element();
    }
    if opening == Phase::Neutral {
        return word
            .text_color(c.text_secondary)
            .child(label)
            .into_any_element();
    }
    let fill = div()
        .absolute()
        .inset_0()
        // Reveal the welcome canvas together with the accent run. Otherwise
        // two layers of glyph antialiasing darken the filled outline until the
        // neutral run disappears, causing a weight jump on the final frame.
        .bg(c.bg)
        .text_color(c.accent_text)
        .child(label.clone())
        .with_visual_animation(
            "guide-welcome-ink",
            animation::motion(
                Duration::from_millis(INK_TIME_MS),
                Easing::CubicBezier {
                    x1: 0.30,
                    y1: 0.10,
                    x2: 0.58,
                    y2: 0.98,
                },
            )
            .delay(Duration::from_millis(INK_DELAY_MS))
            .fill_mode(FillMode::Both)
            .with_property(AnimationProperty::horizontal_reveal(
                HorizontalRevealEdge::Left,
                0.,
                1.,
            )),
        )
        .expect("ink clips a single retained text run");
    word.text_color(c.text_secondary)
        .child(label)
        .child(fill)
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
