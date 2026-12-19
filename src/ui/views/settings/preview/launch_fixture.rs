//! Isolated gameplay-launch gallery. Actions may change only this fixture step or close it.
use super::{Dialog, close, label, open};
use crate::ui::components::{
    button::{command, ghost_button, primary_button},
    modal,
};
use crate::ui::overlays::launcher::presentation::{self, LaunchPhase, LaunchSummary};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Check,
    Load,
    Start,
    Complete,
    Error,
}

impl Stage {
    fn from_step(step: usize) -> Self {
        match step {
            1 => Self::Load,
            2 => Self::Start,
            3 => Self::Complete,
            4 => Self::Error,
            _ => Self::Check,
        }
    }

    fn phase(self) -> LaunchPhase {
        match self {
            Self::Check | Self::Load | Self::Start => LaunchPhase::Running,
            Self::Complete => LaunchPhase::Completed,
            Self::Error => LaunchPhase::Error,
        }
    }

    fn percent(self) -> Option<f64> {
        match self {
            Self::Check => None,
            Self::Load => Some(100. / 3.),
            Self::Start => Some(200. / 3.),
            Self::Complete => Some(100.),
            Self::Error => None,
        }
    }

    fn next(self) -> usize {
        match self {
            Self::Check => 1,
            Self::Load => 2,
            Self::Start => 3,
            Self::Complete | Self::Error => 0,
        }
    }

    fn status_key(self) -> &'static str {
        match self {
            Self::Check => "PreviewGallery.fixture_check_launch",
            Self::Load => "PreviewGallery.fixture_load_launch",
            Self::Start => "PreviewGallery.fixture_start_launch",
            Self::Complete => "PreviewGallery.fixture_complete_launch",
            Self::Error => "Tasks.status.error",
        }
    }
}

pub(super) fn render(c: &ThemeColors, backdrop: Hsla, choice: Dialog, step: usize) -> AnyElement {
    let stage = Stage::from_step(step);
    let summary = presentation::summary(
        c,
        LaunchSummary {
            artwork: ImageSource::from("images/minecraft/Release.png"),
            folder: label("PreviewGallery.fixture_launch_instance"),
            version: SharedString::from("1.21.132"),
            kind: SharedString::from("GDK"),
            phase: stage.phase(),
            phase_label: label(stage.status_key()),
            percent: stage.percent(),
            result: (stage == Stage::Error)
                .then(|| label("PreviewGallery.fixture_launch_no_process")),
        },
        None,
    );
    let body = presentation::body_scroll(summary);
    let primary_label = match stage {
        Stage::Complete => label("PreviewGallery.fixture_restart_launch"),
        Stage::Error => t!("PreviewGallery.fixture_retry"),
        _ => t!("PreviewGallery.fixture_advance"),
    };
    let footer = presentation::footer(c)
        .when(stage == Stage::Complete, |row| {
            row.child(
                ghost_button(
                    c,
                    "preview-launch-failure",
                    label("PreviewGallery.fixture_show_launch_error"),
                )
                .h(px(34.))
                .mr_auto()
                .on_click(move |_, _, cx| open(choice, 4, cx)),
            )
        })
        .child(
            command(c, "preview-launch-close", false)
                .h(px(34.))
                .min_w(px(76.))
                .child(t!("common.close"))
                .on_click(|_, _, cx| close(cx)),
        )
        .child(
            primary_button(c, "preview-launch-next", primary_label)
                .h(px(34.))
                .min_w(px(76.))
                .on_click(move |_, _, cx| open(choice, stage.next(), cx)),
        );
    let card = presentation::card(c, presentation::header(c, close), body, footer);
    modal::dismissible_layer(
        card,
        backdrop,
        Rc::new(close),
        modal::DismissOptions::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn launch_gallery_has_four_simulated_steps_and_an_isolated_failure_state() {
        assert_eq!(Stage::from_step(0).phase(), LaunchPhase::Running);
        assert_eq!(Stage::from_step(0).percent(), None);
        assert_eq!(Stage::from_step(0).next(), 1);
        assert_eq!(Stage::from_step(1).next(), 2);
        assert_eq!(Stage::from_step(2).next(), 3);
        assert_eq!(Stage::from_step(3).phase(), LaunchPhase::Completed);
        assert_eq!(Stage::from_step(3).percent(), Some(100.));
        assert_eq!(Stage::from_step(3).next(), 0);
        assert_eq!(Stage::from_step(4).phase(), LaunchPhase::Error);
        assert_eq!(Stage::from_step(4).percent(), None);
        assert_eq!(Stage::from_step(4).next(), 0);
    }
}
