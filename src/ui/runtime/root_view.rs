use crate::ui::components::dropdown::{self, DropdownOverlayState};
use gpui::{
    AnyView, Context, IntoElement, ParentElement, Render, Styled,
    Subscription, Window, div,
};

#[cfg(target_os = "linux")]
use gpui::BorrowAppContext as _;

pub struct RootView {
    window_id: u64,
    view: AnyView,
    _subscriptions: Vec<Subscription>,
}

impl RootView {
    pub fn new(view: impl Into<AnyView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let window_id = window.window_handle().window_id().as_u64();
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let subscriptions = {
            cx.default_global::<crate::ui::onboarding::state::OnboardingTourState>();
            cx.default_global::<crate::ui::onboarding::targets::ActiveTarget>();
            let mut guide_dropdown_revision = cx.try_global::<DropdownOverlayState>()
                .and_then(|state| state.revision_for_id(window_id, crate::ui::onboarding::LANGUAGE_SELECT_ID));
            let mut main_window_id = cx
                .global::<crate::ui::window::debug::DebugState>()
                .main_window_id;
            let mut subscriptions = vec![
                cx.observe_global::<crate::ui::state::i18n::I18n>(|_this, cx| {
                    // One subscription per native window invalidates its root;
                    // child views decide whether their own cached text is stale
                    // from the language revision during the next render.
                    cx.notify();
                }),
                cx.observe_global::<DropdownOverlayState>(move |_, cx| {
                    let next = cx.global::<DropdownOverlayState>()
                        .revision_for_id(window_id, crate::ui::onboarding::LANGUAGE_SELECT_ID);
                    if next != guide_dropdown_revision {
                        guide_dropdown_revision = next;
                        cx.notify();
                    }
                }),
                cx.observe_global::<crate::ui::onboarding::targets::ActiveTarget>(|_, cx| cx.notify()),
                cx.observe_global::<crate::ui::onboarding::state::OnboardingTourState>(
                    |this, cx| {
                        if cx
                            .global::<crate::ui::window::debug::DebugState>()
                            .main_window_id
                            == Some(this.window_id)
                        {
                            cx.notify();
                        }
                    },
                ),
                cx.observe_global::<crate::ui::state::agreement::AgreementState>(|this, cx| {
                    if cx
                        .global::<crate::ui::window::debug::DebugState>()
                        .main_window_id
                        == Some(this.window_id)
                    {
                        cx.notify();
                    }
                }),
                cx.observe_global::<crate::ui::window::debug::DebugState>(move |this, cx| {
                    let next_main_window_id = cx
                        .global::<crate::ui::window::debug::DebugState>()
                        .main_window_id;
                    if main_window_id != next_main_window_id
                        && (main_window_id == Some(this.window_id)
                            || next_main_window_id == Some(this.window_id))
                    {
                        cx.notify();
                    }
                    main_window_id = next_main_window_id;
                }),
            ];

            #[cfg(target_os = "windows")]
            {
                subscriptions.push(cx.observe_global::<
                    crate::ui::overlays::storage_migration::StorageMigrationState,
                >(|this, cx| {
                    if cx.global::<crate::ui::window::debug::DebugState>().main_window_id == Some(this.window_id) {
                        cx.notify();
                    }
                }));
                cx.default_global::<crate::ui::onboarding::uwp_safety::UwpSafetyGuideState>();
                cx.default_global::<crate::ui::onboarding::uwp_backup_tools::UwpBackupToolsState>();
                subscriptions.push(
                    cx.observe_global::<crate::ui::onboarding::uwp_backup_tools::UwpBackupToolsState>(
                        |this, cx| {
                            if cx.global::<crate::ui::window::debug::DebugState>().main_window_id
                                == Some(this.window_id)
                                && cx.global::<crate::ui::onboarding::uwp_safety::UwpSafetyGuideState>().visible
                            {
                                cx.notify();
                            }
                        },
                    ),
                );
                subscriptions.push(
                    cx.observe_global::<crate::ui::onboarding::uwp_safety::UwpSafetyGuideState>(
                        |this, cx| {
                            if cx
                                .global::<crate::ui::window::debug::DebugState>()
                                .main_window_id
                                == Some(this.window_id)
                            {
                                cx.notify();
                            }
                        },
                    ),
                );
                subscriptions.push(cx.observe_global::<
                    crate::ui::views::download::state::DownloadPageState,
                >(|this, cx| {
                    if cx
                        .global::<crate::ui::window::debug::DebugState>()
                        .main_window_id
                        != Some(this.window_id)
                    {
                        return;
                    }
                    let uwp_download = cx
                        .global::<crate::ui::views::download::state::DownloadPageState>()
                        .game_dialog
                        .as_ref()
                        .and_then(|dialog| {
                            (!dialog.is_gdk
                                && matches!(
                                    dialog.kind,
                                    crate::ui::views::download::state::GameDialogKind::ConfirmDownload
                                ))
                            .then(|| (dialog.package_id.clone(), dialog.version_type))
                        });

                    if let Some((package_id, version_type)) = uwp_download {
                        crate::ui::onboarding::uwp_safety::request_download(
                            package_id,
                            version_type,
                            cx,
                        );
                    } else {
                        crate::ui::onboarding::uwp_safety::clear_download_context(cx);
                    }
                }));
            }

            #[cfg(target_os = "linux")]
            {
                let tour_visible = cx
                    .global::<crate::ui::onboarding::state::OnboardingTourState>()
                    .visible;
                let should_dismiss_runtime = tour_visible && {
                    let runtime = cx.global::<crate::ui::state::linux_runtime::LinuxRuntimeState>();
                    runtime.visible
                        && runtime.status
                            != crate::ui::state::linux_runtime::LinuxRuntimeStatus::Installing
                };
                if should_dismiss_runtime {
                    cx.update_global(
                        |runtime: &mut crate::ui::state::linux_runtime::LinuxRuntimeState, _cx| {
                            runtime.dismiss();
                        },
                    );
                }

                subscriptions.push(
                    cx.observe_global::<crate::ui::state::linux_runtime::LinuxRuntimeState>(
                        |this, cx| {
                            if cx
                                .global::<crate::ui::window::debug::DebugState>()
                                .main_window_id
                                != Some(this.window_id)
                            {
                                return;
                            }
                            let tour_visible = cx
                                .global::<crate::ui::onboarding::state::OnboardingTourState>()
                                .visible;
                            let should_dismiss = tour_visible && {
                                let runtime = cx
                                    .global::<crate::ui::state::linux_runtime::LinuxRuntimeState>();
                                runtime.visible
                                    && runtime.status
                                        != crate::ui::state::linux_runtime::LinuxRuntimeStatus::Installing
                            };
                            if should_dismiss {
                                cx.update_global(
                                    |runtime: &mut crate::ui::state::linux_runtime::LinuxRuntimeState,
                                     _cx| {
                                        runtime.dismiss();
                                    },
                                );
                            }
                            cx.notify();
                        },
                    ),
                );
            }

            subscriptions
        };
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let subscriptions = Vec::new();

        Self {
            window_id,
            view: view.into(),
            _subscriptions: subscriptions,
        }
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div().size_full().child(self.view.clone());

        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            let current_window_id = window.window_handle().window_id().as_u64();
            let main_window_id = cx
                .global::<crate::ui::window::debug::DebugState>()
                .main_window_id;
            #[cfg(windows)]
            let agreement_visible = cx
                .global::<crate::ui::state::agreement::AgreementState>()
                .is_visible();
            #[cfg(windows)]
            if !agreement_visible
                && main_window_id == Some(current_window_id)
                && let Some(overlay) = crate::ui::overlays::storage_migration::render(window, cx)
            {
                return root.child(overlay);
            }
            let tour_visible = cx.global::<crate::ui::onboarding::state::OnboardingTourState>().visible;

            #[cfg(target_os = "windows")]
            let platform_blocker_visible = {
                let prereq = cx.global::<crate::ui::state::launch_prereq::LaunchPrereqState>();
                prereq.visible && !prereq.is_onboarding()
            };
            #[cfg(target_os = "linux")]
            let platform_blocker_visible = {
                let runtime = cx.global::<crate::ui::state::linux_runtime::LinuxRuntimeState>();
                runtime.visible
                    && runtime.status
                        == crate::ui::state::linux_runtime::LinuxRuntimeStatus::Installing
            };

            if !cx.global::<crate::ui::state::agreement::AgreementState>().shows_standalone()
                && !platform_blocker_visible
                && tour_visible
                && main_window_id == Some(current_window_id)
            {
                let tour_state = cx.global::<crate::ui::onboarding::state::OnboardingTourState>();
                root = root.child(crate::ui::onboarding::render_onboarding_tour(
                    tour_state, window, cx,
                ));
            }

            #[cfg(target_os = "windows")]
            if !agreement_visible
                && !platform_blocker_visible
                && !tour_visible
                && main_window_id == Some(current_window_id)
                && cx
                    .global::<crate::ui::onboarding::uwp_safety::UwpSafetyGuideState>()
                    .visible
            {
                let guide = cx.global::<crate::ui::onboarding::uwp_safety::UwpSafetyGuideState>();
                root = root.child(crate::ui::onboarding::uwp_safety::render_uwp_safety_guide(
                    guide, window, cx,
                ));
            }
        }

        if !cx.global::<crate::ui::state::agreement::AgreementState>().shows_standalone()
            && let Some(menu) = cx.try_global::<DropdownOverlayState>()
            && menu.revision_for_id(window.window_handle().window_id().as_u64(),
                crate::ui::onboarding::LANGUAGE_SELECT_ID).is_some()
        {
            root = root.child(div().absolute().inset_0().child(dropdown::render_overlay(window, menu)));
        }
        root
    }
}
