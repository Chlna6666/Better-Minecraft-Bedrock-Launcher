pub mod anchor;
mod guided_overlay;
mod presentation;
pub mod state;
#[cfg(target_os = "windows")]
pub mod uwp_backup_tools;
#[cfg(target_os = "windows")]
pub mod uwp_safety;

use gpui::{App, AppContext as _, BorrowAppContext as _, SharedString};

#[cfg(target_os = "linux")]
use state::{OnboardingPlatformSummary, OnboardingSummaryItem};
use state::{OnboardingScene, OnboardingTourState};

pub use presentation::render_onboarding_tour;

/// The guide and Launcher settings edit the same persisted CurseForge source.
/// Keep filesystem writes on the IO worker and never block the GPUI click path.
pub(crate) fn select_curseforge_source(source: &'static str, cx: &mut App) {
    if !matches!(source, "official" | "mirror" | "custom") {
        return;
    }
    cx.update_global(
        |settings: &mut crate::ui::views::settings::state::SettingsPageState, _| {
            settings.download_curseforge_api_source = SharedString::from(source);
        },
    );
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            let mut changed = false;
            crate::config::settings::update(|config| {
                changed = config.launcher.download.curseforge_api_source != source;
                config.launcher.download.curseforge_api_source = source.to_string();
            })?;
            Ok::<bool, std::io::Error>(changed)
        })
        .await;
        match result {
            Ok(Ok(true)) => {
                cx.update(crate::ui::views::download::curseforge::on_api_source_changed)?;
            }
            Ok(Ok(false)) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "保存引导页 CurseForge API 源失败");
            }
            Err(error) => {
                tracing::warn!(%error, "引导页 CurseForge API 源保存任务失败");
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

pub fn reopen(cx: &mut App) {
    cx.update_default_global(|state: &mut OnboardingTourState, _cx| state.reopen());
    apply_scene_route(OnboardingScene::Welcome, cx);
}

pub fn advance(cx: &mut App) {
    let next = cx.read_global(|state: &OnboardingTourState, _cx| state.scene.next());
    cx.update_global(|state: &mut OnboardingTourState, _cx| state.set_scene(next));
    apply_scene_route(next, cx);
    #[cfg(target_os = "linux")]
    if next == OnboardingScene::PlatformSetup {
        start_platform_scan(cx);
    }
}

pub fn back(cx: &mut App) {
    let previous = cx.read_global(|state: &OnboardingTourState, _cx| state.scene.previous());
    cx.update_global(|state: &mut OnboardingTourState, _cx| {
        state.set_scene(previous);
    });
    apply_scene_route(previous, cx);
    #[cfg(target_os = "linux")]
    if previous == OnboardingScene::PlatformSetup {
        start_platform_scan(cx);
    }
}

pub fn skip(cx: &mut App) {
    complete(cx, None);
}

pub fn finish(cx: &mut App) {
    complete(cx, Some(crate::ui::navigation::AppRoute::Home));
}

pub fn finish_to_download(cx: &mut App) {
    complete(cx, Some(crate::ui::navigation::AppRoute::Download));
}

pub fn finish_to_manage(cx: &mut App) {
    complete(cx, Some(crate::ui::navigation::AppRoute::Manage));
}

#[cfg(target_os = "linux")]
pub fn open_platform_settings(cx: &mut App) {
    cx.update_global(
        |state: &mut crate::ui::views::settings::state::SettingsPageState, _cx| {
            state.tab = crate::ui::views::settings::state::SettingsTab::ProtonGdk;
        },
    );
    crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Settings);
}

fn complete(cx: &mut App, route: Option<crate::ui::navigation::AppRoute>) {
    // Leave the interaction path immediately. Persisting settings.toml performs synchronous
    // filesystem work (including an explicit flush and legacy-file cleanup), so running it here
    // would stall the GPUI foreground executor on the user's click.
    cx.update_global(|state: &mut OnboardingTourState, _cx| state.finish());

    cx.spawn(async move |cx| {
        let persisted =
            crate::tasks::runtime::blocking::run_io(crate::config::onboarding::complete).await;

        cx.update(|cx| match persisted {
            Ok(Ok(())) => finish_persisted_onboarding(route, cx),
            Ok(Err(error)) => restore_onboarding_after_persist_error(error.to_string(), cx),
            Err(error) => restore_onboarding_after_persist_error(error, cx),
        })?;

        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn restore_onboarding_after_persist_error(error: String, cx: &mut App) {
    cx.update_global(|state: &mut OnboardingTourState, _cx| {
        // finish() hid the overlay before I/O started so the foreground thread could return
        // immediately. Restore the same scene if persistence failed, preserving the previous
        // user-visible failure semantics without putting disk I/O back on the UI thread.
        state.visible = true;
        state.set_persist_error(crate::localized_text!(
            "Onboarding.error.persist",
            error = error
        ));
    });
}

fn finish_persisted_onboarding(route: Option<crate::ui::navigation::AppRoute>, cx: &mut App) {
    #[cfg(target_os = "windows")]
    cx.update_global(
        |state: &mut crate::ui::state::launch_prereq::LaunchPrereqState, _cx| {
            if state.is_onboarding() {
                state.finish_onboarding();
            }
        },
    );

    if let Some(route) = route {
        prepare_route(route, cx);
        crate::ui::navigation::navigate_to(cx, route);
    }

    #[cfg(target_os = "windows")]
    uwp_safety::activate_pending(cx);
}

fn apply_scene_route(scene: OnboardingScene, cx: &mut App) {
    use crate::ui::views::download::state::DownloadTab;

    match scene {
        OnboardingScene::Welcome | OnboardingScene::Finish => {
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Home);
        }
        OnboardingScene::DownloadNavigation | OnboardingScene::GameDownload => {
            #[cfg(target_os = "android")]
            prepare_download(DownloadTab::ResourcePack, cx);
            #[cfg(not(target_os = "android"))]
            prepare_download(DownloadTab::Game, cx);
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Download);
        }
        OnboardingScene::ResourcePackDownload => {
            prepare_download(DownloadTab::ResourcePack, cx);
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Download);
        }
        OnboardingScene::ModDownload => {
            prepare_download(DownloadTab::Mod, cx);
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Download);
        }
        OnboardingScene::ImportPackage => {
            #[cfg(target_os = "android")]
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Manage);
            #[cfg(not(target_os = "android"))]
            {
                prepare_download(DownloadTab::Game, cx);
                crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Download);
            }
        }
        OnboardingScene::TasksOverview => {
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Tasks);
        }
        OnboardingScene::ManageOverview | OnboardingScene::ManageContent => {
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Manage);
        }
        OnboardingScene::SettingsOverview => {
            cx.update_global(
                |state: &mut crate::ui::views::settings::state::SettingsPageState, _cx| {
                    state.tab = crate::ui::views::settings::state::SettingsTab::Launcher;
                },
            );
            crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Settings);
        }
        OnboardingScene::ToolsOverview => {
            crate::ui::navigation::navigate_target(cx, crate::ui::navigation::RouteTarget::Tools);
        }
        OnboardingScene::PlatformSetup => {
            #[cfg(target_os = "linux")]
            {
                cx.update_global(
                    |state: &mut crate::ui::views::settings::state::SettingsPageState, _cx| {
                        state.tab = crate::ui::views::settings::state::SettingsTab::ProtonGdk;
                    },
                );
                crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Settings);
            }
            #[cfg(not(target_os = "linux"))]
            {
                crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Home);
            }
        }
    }
}

fn prepare_route(route: crate::ui::navigation::AppRoute, cx: &mut App) {
    if route == crate::ui::navigation::AppRoute::Download {
        use crate::ui::views::download::state::DownloadTab;
        #[cfg(target_os = "android")]
        prepare_download(DownloadTab::ResourcePack, cx);
        #[cfg(not(target_os = "android"))]
        prepare_download(DownloadTab::Game, cx);
    }
}

fn prepare_download(tab: crate::ui::views::download::state::DownloadTab, cx: &mut App) {
    cx.update_global(
        |state: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
            if state.tab != tab {
                state.tab_anim_from = state.tab;
                state.tab_anim_seq = state.tab_anim_seq.wrapping_add(1);
            }
            state.tab = tab;
            state.search_query = SharedString::from("");
            match tab {
                crate::ui::views::download::state::DownloadTab::Plugin => state.page_index = 0,
                crate::ui::views::download::state::DownloadTab::Game => {
                    state.page_index = 0;
                    state
                        .game_rows_scroll
                        .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
                }
                crate::ui::views::download::state::DownloadTab::ResourcePack => {
                    state.curseforge_page_index = 0;
                    state
                        .curseforge_results_scroll
                        .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
                    state
                        .curseforge_sidebar_scroll
                        .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
                }
                crate::ui::views::download::state::DownloadTab::Mod => {
                    state.levilauncher_page_index = 0;
                    state
                        .levilauncher_scroll
                        .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
                }
            }
        },
    );
}

#[cfg(target_os = "linux")]
fn start_platform_scan(cx: &mut App) {
    let request_id =
        cx.update_global(|state: &mut OnboardingTourState, _cx| state.begin_platform_scan());

    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(build_platform_summary).await;
        cx.update(|cx| match result {
            Ok(summary) => {
                cx.update_global(|state: &mut OnboardingTourState, _cx| {
                    state.apply_platform_summary(request_id, summary);
                });
            }
            Err(error) => {
                cx.update_global(|state: &mut OnboardingTourState, _cx| {
                    state.set_error(
                        request_id,
                        crate::localized_text!("Onboarding.error.platform_check", error = error),
                    );
                });
            }
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

#[cfg(target_os = "linux")]
fn build_platform_summary() -> OnboardingPlatformSummary {
    let check = crate::core::linux_runtime::check_linux_runtime();
    let versions = crate::utils::file_ops::bmcbl_subdir("versions");
    let local_versions = std::fs::read_dir(versions)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .count()
        })
        .unwrap_or(0);
    let runner = check.runner.as_ref().map(|runner| {
        format!(
            "{} · {}",
            runner.kind.display_name(),
            runner.executable.display()
        )
    });
    let ready = check.is_ready();

    OnboardingPlatformSummary {
        ready,
        missing_reason: check.missing_reason.as_deref().map(str::to_owned),
        distribution_name: check.distribution_name.to_string(),
        runner,
        local_versions,
        items: vec![
            OnboardingSummaryItem {
                label: crate::i18n_key!("Onboarding.platform.distribution"),
                warning: false,
            },
            OnboardingSummaryItem {
                label: crate::i18n_key!("Onboarding.platform.runtime"),
                warning: !ready,
            },
            OnboardingSummaryItem {
                label: crate::i18n_key!("Onboarding.platform.local_versions"),
                warning: false,
            },
        ],
    }
}

pub(crate) fn scene_is(cx: &App, scene: OnboardingScene) -> bool {
    cx.try_global::<OnboardingTourState>()
        .is_some_and(|state| state.visible && state.scene == scene)
}

pub(crate) fn scene_label(scene: OnboardingScene) -> SharedString {
    match scene {
        OnboardingScene::Welcome => t!("Onboarding.scene.welcome"),
        OnboardingScene::DownloadNavigation => t!("Onboarding.scene.download_navigation"),
        OnboardingScene::GameDownload => t!("Onboarding.scene.game_download"),
        OnboardingScene::ResourcePackDownload => t!("Onboarding.scene.resource_pack"),
        OnboardingScene::ModDownload => t!("Onboarding.scene.mods"),
        OnboardingScene::ImportPackage => t!("Onboarding.scene.import"),
        OnboardingScene::TasksOverview => t!("Onboarding.scene.tasks"),
        OnboardingScene::ManageOverview => t!("Onboarding.scene.manage"),
        OnboardingScene::ManageContent => t!("Onboarding.scene.manage_content"),
        OnboardingScene::SettingsOverview => t!("Onboarding.scene.settings"),
        OnboardingScene::ToolsOverview => t!("Onboarding.scene.tools"),
        OnboardingScene::PlatformSetup => {
            #[cfg(target_os = "linux")]
            {
                SharedString::from("Proton-GDK")
            }
            #[cfg(not(target_os = "linux"))]
            {
                t!("Onboarding.scene.finish")
            }
        }
        OnboardingScene::Finish => t!("Onboarding.scene.finish"),
    }
}
