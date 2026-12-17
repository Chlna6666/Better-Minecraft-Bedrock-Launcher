//! One window-owned entrance for the real Home surface. No overlay or input gate.
use super::MainWindowView;
use gpui::*;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(crate) enum Zone {
    Title,
    Center,
    Rail,
}

impl Zone {
    fn timing(self) -> (&'static str, f32, u64, u64) {
        match self {
            Self::Title => ("startup-title", 0.73, 0, 165),
            Self::Center => ("startup-center", 0.70, 28, 165),
            Self::Rail => ("startup-rail", 0.61, 56, 165),
        }
    }
}

const TOTAL_MS: u64 = 221;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Frame {
    Waiting,
    Playing(u64),
    #[default]
    Settled,
}

impl Frame {
    pub(crate) fn paint(self, zone: Zone, content: Div) -> AnyElement {
        let (key, alpha, delay, duration) = zone.timing();
        match self {
            Self::Settled => content.into_any_element(),
            Self::Waiting => content.opacity(alpha).into_any_element(),
            Self::Playing(sequence) => content
                .with_visual_animation(
                    (key, sequence),
                    Animation::from_spec(
                        AnimationSpec::new(Duration::from_millis(duration))
                            .ease(match zone {
                                // Keep the beginning visible through the native window handoff.
                                Zone::Title => Easing::CubicBezier {
                                    x1: 0.,
                                    y1: 0.,
                                    x2: 0.58,
                                    y2: 1.,
                                },
                                _ => Easing::OutCubic,
                            })
                            .fill_mode(FillMode::Both),
                    )
                    .delay(Duration::from_millis(delay))
                    .with_opacity(alpha, 1.),
                )
                .expect("startup zones use retained opacity")
                .into_any_element(),
        }
    }
}

pub(super) struct Entrance {
    frame: Frame,
    pub(super) sequence: u64,
    started: Option<Instant>,
    explicit_preview: bool,
    probe_running: bool,
}

impl Default for Entrance {
    fn default() -> Self {
        Self {
            frame: Frame::Waiting,
            sequence: 0,
            started: None,
            explicit_preview: false,
            probe_running: false,
        }
    }
}

impl Entrance {
    pub(super) fn prepare(
        &mut self,
        eligible: bool,
        home_loaded: bool,
        motion_enabled: bool,
        window: &mut Window,
        cx: &mut Context<MainWindowView>,
    ) -> Frame {
        use crate::ui::views::settings::state::SettingsPageState;
        let sequence = cx.global::<super::AppChromeState>().startup_replay_sequence;
        let preview = sequence != self.sequence;
        self.sequence = sequence;
        let now = window.animation_time();
        if self.started.is_some_and(|start| {
            now.saturating_duration_since(start) >= Duration::from_millis(TOTAL_MS)
        }) {
            self.settle();
        }
        if !eligible || !motion_enabled {
            self.settle();
        } else if preview && !matches!(self.frame, Frame::Playing(_)) {
            self.frame = Frame::Waiting;
            self.explicit_preview = true;
        } else if !cx.global::<SettingsPageState>().show_launch_animation && !self.explicit_preview
        {
            self.settle();
        }

        if self.frame != Frame::Waiting || !home_loaded {
            return self.frame;
        }
        if window.is_window_visible() && window.is_content_ready() {
            self.started = Some(now);
            self.frame = Frame::Playing(sequence);
            // Remove completed tracks even if the launcher sits idle.
            cx.spawn(async move |owner, cx| {
                Timer::after(Duration::from_millis(TOTAL_MS)).await;
                owner.update(cx, |view, cx| {
                    if view.startup_entrance.started == Some(now) {
                        view.startup_entrance.settle();
                        cx.notify();
                    }
                })
            })
            .detach_logged(cx);
        } else if !self.probe_running {
            self.probe_running = true;
            let handle = window.any_window_handle();
            cx.spawn(async move |owner, cx| -> anyhow::Result<()> {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    Timer::after(Duration::from_millis(16)).await;
                    let ready = handle.update(cx, |_, window, _| {
                        window.is_window_visible() && window.is_content_ready()
                    })?;
                    let expired = Instant::now() >= deadline;
                    let done = owner.update(cx, |view, cx| {
                        let entrance = &mut view.startup_entrance;
                        if entrance.frame != Frame::Waiting || ready || expired {
                            entrance.probe_running = false;
                            if entrance.frame == Frame::Waiting {
                                if expired && !ready {
                                    entrance.settle();
                                }
                                cx.notify();
                            }
                            return true;
                        }
                        false
                    })?;
                    if done {
                        return Ok(());
                    }
                }
            })
            .detach_logged(cx);
        }
        self.frame
    }

    pub(super) fn settle(&mut self) {
        self.frame = Frame::Settled;
        self.started = None;
        self.explicit_preview = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn three_readable_tracks_overlap_and_finish_in_a_single_short_entrance() {
        let (_, title_alpha, title_start, title_duration) = Zone::Title.timing();
        let (_, center_alpha, center_start, center_duration) = Zone::Center.timing();
        let (_, rail_alpha, rail_start, rail_duration) = Zone::Rail.timing();
        assert!(title_alpha > center_alpha && center_alpha > rail_alpha && rail_alpha >= 0.60);
        assert_eq!(title_start, 0);
        assert!(center_start > title_start && center_start < title_start + title_duration);
        assert!(rail_start > center_start && rail_start < center_start + center_duration);
        assert_eq!(rail_start + rail_duration, TOTAL_MS);
        assert!(TOTAL_MS < 250);
    }
}
