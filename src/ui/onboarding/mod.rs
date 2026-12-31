mod coach;
mod destination;
mod greeting;
mod lesson_copy;
mod presentation;
pub mod state;
pub(crate) mod targets;
#[cfg(target_os = "windows")]
pub mod uwp_backup_tools;
#[cfg(target_os = "windows")]
pub mod uwp_safety;

use gpui::{App, BorrowAppContext as _};
use state::OnboardingTourState;

pub use presentation::render_onboarding_tour;
pub(crate) use presentation::{LANGUAGE_SELECT_ID, preview};

pub fn reopen(cx: &mut App) {
    cx.update_default_global(|state: &mut OnboardingTourState, _| state.reopen());
    cx.update_default_global(|target: &mut targets::ActiveTarget, _| target.set(None));
}

fn finish(cx: &mut App) {
    // Closing the optional directory is never a substitute for agreement consent.
    if !cx.global::<crate::ui::state::agreement::AgreementState>().accepted {
        return;
    }

    let settings = cx.global::<crate::ui::views::settings::state::SettingsPageState>();
    if settings.stats_saving {
        return;
    }
    let stats_choice = settings.stats_upload;
    let generation = cx.update_global(|state: &mut OnboardingTourState, _| {
        if !state.visible {
            return None;
        }
        state.visible = false;
        state.finishing = true;
        state.coach = None;
        state.error = None;
        Some(state.generation)
    });
    cx.update_default_global(|target: &mut targets::ActiveTarget, _| target.set(None));
    let Some(generation) = generation else {
        return;
    };
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            crate::config::onboarding::complete(Some(stats_choice))
        }).await;
        cx.update(|cx| {
            let error = match result {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error.to_string()),
                Err(error) => Some(error),
            };
            let completed = cx.update_global(|state: &mut OnboardingTourState, _| {
                if state.generation != generation || !state.finishing {
                    return false;
                }
                state.finishing = false;
                if let Some(error) = error {
                    state.visible = true;
                    state.error = Some(crate::localized_text!(
                        "Onboarding.error.persist",
                        error = error
                    ));
                    false
                } else {
                    true
                }
            });
            if !completed {
                return;
            }
            #[cfg(target_os = "linux")]
            crate::ui::hooks::use_linux_runtime::onboarding_finished(cx);
            #[cfg(target_os = "windows")]
            {
                cx.update_global(
                    |state: &mut crate::ui::state::launch_prereq::LaunchPrereqState, _| {
                        if state.is_onboarding() {
                            state.finish_onboarding();
                        }
                    },
                );
                uwp_safety::activate_pending(cx);
            }
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}
