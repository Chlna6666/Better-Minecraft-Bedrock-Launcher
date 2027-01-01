use gpui::prelude::FluentBuilder as _;
use gpui::*;

use crate::core::minecraft::launcher::preflight::{LaunchPlatform, detect_platform};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::components::{button, dialog, modal, progress, toast, tooltip::Tooltip};
use crate::ui::hooks::launcher::{
    cancel_prerequisites, dismiss_prerequisites, enable_developer_mode, install_game_input,
    install_uwp_dependencies, install_windows_app_sdk, open_developer_mode_settings,
    recheck_prerequisites,
};
use crate::ui::state::i18n::I18n;
use crate::ui::state::launch_prereq::{LaunchPrereqOperation, LaunchPrereqState};
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use crate::utils::mc_dependency::windows_app_sdk::{InstallerSource, RELEASES_URL};
use crate::utils::mc_dependency::{GAMEINPUT_RELEASES_URL, GameInputInstallerSource};

pub(super) fn render(state: &LaunchPrereqState, window: &mut Window, cx: &App) -> AnyElement {
    if !state.visible {
        return div().into_any_element();
    }

    let now = window.animation_time();
    let theme_state = cx.global::<ThemeState>();
    let colors = theme_state.colors(now);
    let i18n = cx.global::<I18n>();
    let version = state.version.as_ref();
    let platform = state
        .check
        .as_ref()
        .map(|check| check.platform)
        .or_else(|| version.map(|version| detect_platform(version.kind.as_ref())))
        .unwrap_or(LaunchPlatform::Uwp);
    let platform_label = match platform {
        LaunchPlatform::Uwp => t!("common.uwp"),
        LaunchPlatform::Gdk => t!("common.gdk"),
    };
    let subtitle = version
        .map(|version| {
            t!(
                "LaunchPrereq.subtitle",
                name = &version.name,
                folder = &version.folder,
                version = &version.version
            )
        })
        .unwrap_or_else(|| t!("LaunchPrereq.waitingAction"));
    let action_enabled = !state.is_busy();
    #[cfg(target_arch = "aarch64")]
    if action_enabled && crate::ui::views::tools::emulation::is_open(crate::ui::views::tools::emulation::LAUNCH_SCOPE, cx) {
        use crate::ui::views::tools::emulation;
        return modal::layer(emulation::card(&colors, window.viewport_size(), cx, emulation::LAUNCH_SCOPE), colors.backdrop);
    }

    let mut content = div()
        .id("launch-prerequisite-scroll")
        .flex_shrink()
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .scrollbar_width(px(5.))
        .flex()
        .flex_col()
        .gap(px(12.));

    if let Some(admin_notice) = state.admin_notice.as_ref() {
        content = content.child(status_banner(
            &colors,
            lucide_gpui::icon!(shield_alert),
            colors.stat_orange_bg,
            colors.stat_orange_text,
            admin_notice.clone(),
        ));
    }
    if let Some(error_message) = state.error_message.as_ref() {
        content = content.child(status_banner(
            &colors,
            lucide_gpui::icon!(circle_x),
            Hsla {
                a: 0.14,
                ..colors.danger
            },
            colors.danger,
            error_message.clone(),
        ));
    }

    if let Some(operation) = state.operation {
        let label = operation_label(operation, i18n);
        let spinner = svg()
            .path(lucide_gpui::icon!(loader_circle))
            .size(px(18.))
            .flex_none()
            .text_color(colors.accent)
            .with_visual_animation(
                "launch-prereq-busy-spinner",
                Animation::new(std::time::Duration::from_millis(900))
                    .repeat()
                    .with_property(AnimationProperty::rotation(
                        radians(0.),
                        radians(std::f32::consts::TAU),
                    )),
            )
            .expect("prerequisite spinner rotation is a renderer visual property");
        let percent = state.progress_percent.map(|p| p.min(100));
        content = content.child(
            v_stack()
                .flex_none()
                .gap(px(8.))
                .child(
                    h_stack()
                        .items_center()
                        .gap(px(10.))
                        .child(spinner)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(label.clone()),
                        )
                        .when_some(percent, |row, p| {
                            row.child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(colors.text_secondary)
                                    .child(format!("{p}%")),
                            )
                        }),
                )
                .when_some(percent, |col, p| {
                    col.child(progress::meter(&colors, p as f32 / 100., px(5.)))
                })
                .when(
                    !state.progress_stage.is_empty() && state.progress_stage != label,
                    |col| col.child(detail(&colors, state.progress_stage.clone())),
                )
                .when_some(state.progress_target.clone(), |col, target| {
                    col.child(source(&colors, "prereq-target", target))
                }),
        );
    }
    let actions = colors.system_actions();
    if let Some(check) = &state.check {
        let mut first = true;
        let mut issue = |title: SharedString, description: SharedString| {
            let row = v_stack()
                .flex_none()
                .gap(px(8.))
                .py(px(4.))
                .when(!first, |row| {
                    row.border_t_1().border_color(colors.border).pt(px(16.))
                })
                .child(
                    div()
                        .text_size(px(15.))
                        .line_height(px(21.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(detail(&colors, description));
            let primary = first;
            first = false;
            (row, primary)
        };
        let controls = || h_stack().flex_wrap().justify_end().gap(px(8.)).pt(px(4.));
        #[cfg(not(target_arch = "aarch64"))]
        if super::architecture_visible(&check.architecture) {
            let (section, _) = issue(t!("LaunchPrereq.architecture.title"), super::architecture_description(&check.architecture));
            content = content.child(section);
        }
        #[cfg(target_arch = "aarch64")]
        if super::architecture_visible(&check.architecture) {
            use crate::ui::views::tools::emulation;
            content = content.child(super::architecture_section(&colors, &check.architecture, emulation::LAUNCH_SCOPE, action_enabled));
        }
        #[cfg(target_arch = "aarch64")]
        if super::third_party_emulation_visible(&check.architecture) {
            use crate::ui::views::tools::emulation;
            content = content.child(emulation::entry(&colors, emulation::LAUNCH_SCOPE, action_enabled));
        }
        if super::manual_game_input(check) {
            let (section, _) = issue(
                t!("LaunchPrereq.issueGameInput.manualTitle"),
                t!("LaunchPrereq.issueGameInput.manualDescription"),
            );
            content = content.child(section.child(controls().child(action(
                &actions, "prereq-gameinput-docs", t!("LaunchPrereq.emulation.documentation"),
                action_enabled, false, super::open_game_input_docs,
            ))));
        }
        if check.developer_mode_required {
            let (section, primary) = issue(
                t!("LaunchPrereq.issueDeveloperMode.title"),
                t!("LaunchPrereq.issueDeveloperMode.description"),
            );
            content = content.child(
                section.child(
                    controls()
                        .child(action(
                            &actions,
                            "prereq-open-settings",
                            t!("LaunchPrereq.issueDeveloperMode.openSettings"),
                            action_enabled,
                            primary,
                            open_developer_mode_settings,
                        ))
                        .child(action(
                            &actions,
                            "prereq-modify-registry",
                            t!("LaunchPrereq.issueDeveloperMode.modifyRegistry"),
                            action_enabled,
                            false,
                            enable_developer_mode,
                        )),
                ),
            );
        }
        if !check.missing_uwp_dependencies.is_empty() {
            let (section, primary) = issue(
                t!("LaunchPrereq.issueUwpDependencies.title"),
                t!("LaunchPrereq.issueUwpDependencies.manualHint"),
            );
            content = content.child(
                section
                    .child(dependency_list(&colors, check, action_enabled))
                    .child(controls().child(action(
                        &actions,
                        "prereq-install-uwp",
                        t!("LaunchPrereq.issueUwpDependencies.install"),
                        action_enabled,
                        primary,
                        install_uwp_dependencies,
                    ))),
            );
        }
        if let Some(plan) = check.game_input_plan.as_ref() {
            let description = match plan.source {
                GameInputInstallerSource::Local => {
                    t!("LaunchPrereq.issueGameInput.descriptionLocal")
                }
                GameInputInstallerSource::Download => {
                    t!("LaunchPrereq.issueGameInput.descriptionDownload")
                }
            };
            let source_label = match plan.source {
                GameInputInstallerSource::Local => {
                    SharedString::from(plan.installer_path.display().to_string())
                }
                GameInputInstallerSource::Download => SharedString::from(GAMEINPUT_RELEASES_URL),
            };

            let (section, primary) = issue(t!("LaunchPrereq.issueGameInput.title"), description);
            content = content.child(
                section
                    .child(source(&colors, "game-input-source", source_label))
                    .child(controls().child(action(
                        &actions,
                        "prereq-install-game-input",
                        t!("LaunchPrereq.issueGameInput.install"),
                        action_enabled,
                        primary,
                        install_game_input,
                    ))),
            );
        }
        if let Some(plan) = check.windows_app_sdk_plan.as_ref() {
            let description = match plan.source {
                InstallerSource::Local => {
                    t!("LaunchPrereq.issueWindowsAppSdk.descriptionLocal")
                }
                InstallerSource::Download => {
                    t!("LaunchPrereq.issueWindowsAppSdk.descriptionDownload")
                }
            };
            let source_label = match plan.source {
                InstallerSource::Local => {
                    SharedString::from(plan.installer_path.display().to_string())
                }
                InstallerSource::Download => SharedString::from(RELEASES_URL),
            };

            let (section, primary) =
                issue(t!("LaunchPrereq.issueWindowsAppSdk.title"), description);
            content = content.child(
                section
                    .child(source(&colors, "app-sdk-source", source_label))
                    .child(controls().child(action(
                        &actions,
                        "prereq-install-app-sdk",
                        t!("LaunchPrereq.issueWindowsAppSdk.install"),
                        action_enabled,
                        primary,
                        install_windows_app_sdk,
                    ))),
            );
        }
    }
    let recheck_button = action(
        &actions,
        "prereq-recheck",
        t!("LaunchPrereq.recheck"),
        action_enabled,
        false,
        recheck_prerequisites,
    );
    let close_button = button::secondary_button(&actions, "prereq-cancel", t!("common.cancel"))
        .on_click(|_, _, cx| {
            if cx.global::<LaunchPrereqState>().is_busy() {
                cancel_prerequisites(cx);
            } else {
                dismiss_prerequisites(cx);
            }
        });

    modal::layer(
        render_shell(
            &colors,
            t!("LaunchPrereq.attention"),
            subtitle,
            platform_label,
            window.viewport_size(),
            state.is_busy(),
            content,
            recheck_button,
            close_button,
        ),
        colors.backdrop,
    )
    .into_any_element()
}

fn action(
    c: &ThemeColors,
    id: &'static str,
    label: SharedString,
    enabled: bool,
    primary: bool,
    handler: fn(&mut App),
) -> AnyElement {
    if !enabled {
        return button::disabled_command(c, label, primary, false).into_any_element();
    }
    button::command(c, id, primary)
        .child(label)
        .on_click(move |_, _, cx| handler(cx))
        .into_any_element()
}
fn detail(c: &ThemeColors, text: SharedString) -> Div {
    div()
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(c.text_secondary)
        .child(text)
}
fn source(c: &ThemeColors, id: &'static str, text: SharedString) -> Stateful<Div> {
    Tooltip::new(text.clone()).attach(
        div()
            .id(id)
            .truncate()
            .text_size(px(12.))
            .text_color(c.text_muted)
            .child(text),
    )
}
fn render_shell(
    colors: &ThemeColors,
    title: SharedString,
    subtitle: SharedString,
    platform_label: SharedString,
    viewport: Size<Pixels>,
    busy: bool,
    content: impl IntoElement,
    recheck_button: AnyElement,
    close_button: Stateful<Div>,
) -> Stateful<Div> {
    let compact = viewport.width <= px(760.);
    let inset = px(if compact { 16. } else { 24. });
    let shell_width = px(472.).min((viewport.width - px(32.)).max(px(0.)));
    let header = if busy {
        // A system repair cannot be dismissed through the title bar while it is active.
        dialog::header(colors, title, None::<SharedString>).px(inset)
    } else {
        dialog::title_bar(colors, title, dismiss_prerequisites).pl(inset)
    };
    let summary = h_stack()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.))
        .px(inset)
        .pb(px(14.))
        .flex_none()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(colors.text_secondary)
                .line_clamp(2)
                .child(subtitle),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_muted)
                .child(platform_label),
        );
    dialog::container(colors, shell_width)
        .id("launch-prerequisite-dialog")
        .debug_selector(|| "launch-prerequisite-dialog".to_string())
        .max_h(viewport.height * 0.90)
        .child(header.flex_none())
        .child(summary)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_shrink()
                .min_h(px(0.))
                .overflow_hidden()
                .px(inset)
                .pb(px(12.))
                .child(content),
        )
        .child(
            dialog::actions(
                colors,
                button::ghost_button(colors, "prereq-copy-log", t!("LaunchPage.copy_logs"))
                    .on_click(|_, _, cx| {
                        crate::ui::hooks::launcher::copy_error(cx);
                    }),
                h_stack()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(recheck_button)
                    .child(close_button),
            )
            .justify_between()
            .debug_selector(|| "prereq-footer".to_string())
            .px(inset),
        )
}

pub(crate) fn dependency_list(
    colors: &ThemeColors,
    check: &crate::core::minecraft::launcher::preflight::LaunchPrerequisiteCheck,
    enabled: bool,
) -> Div {
    let mut list = v_stack().flex_none().gap(px(8.));
    // MCAPPX distributes the desktop UWP frameworks together. Its installer excludes GDK.
    for gaming in [false, true] {
        let mut group = check
            .missing_uwp_dependencies
            .iter()
            .enumerate()
            .filter(|(_, dep)| (dep.name == "Microsoft.GamingServices") == gaming)
            .peekable();
        if group.peek().is_none() {
            continue;
        }
        list = list
            .children(group.map(|(index, dep)| {
                let name = dep.name.clone();
                h_stack()
                    .items_center()
                    .gap(px(8.))
                    .flex_none()
                    .child(
                        v_stack()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name.clone()),
                            )
                            .child(detail(colors, format_uwp_dependency_issue_reason(dep))),
                    )
                    .child(
                        Tooltip::new(t!("LaunchPrereq.issueUwpDependencies.copy")).attach(
                            button::icon_action(
                                colors,
                                ("prereq-copy-name", index),
                                lucide_gpui::icon!(copy),
                            )
                            .debug_selector(move || format!("prereq-copy-name-{index}"))
                            .size(px(32.))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                                toast::success(cx, t!("LaunchPrereq.issueUwpDependencies.copied"));
                            }),
                        ),
                    )
            }))
            .when(
                enabled && (gaming || check.platform == LaunchPlatform::Uwp),
                |list| {
                    let (id, label, url) = if gaming {
                        (
                            "prereq-gaming",
                            t!("LaunchPrereq.issueUwpDependencies.gaming"),
                            "https://www.mcappx.com/download/xbox-gaming-services/",
                        )
                    } else {
                        (
                            "prereq-framework",
                            t!("LaunchPrereq.issueUwpDependencies.framework"),
                            "https://www.mcappx.com/download/mc-framework/",
                        )
                    };
                    list.child(
                        h_stack().child(
                            button::ghost_control(colors, id)
                                .debug_selector(|| id.to_string())
                                .text_color(colors.accent_text)
                                .child(label)
                                .child(
                                    svg()
                                        .path(lucide_gpui::icon!(external_link))
                                        .size(px(14.))
                                        .text_color(colors.accent_text),
                                )
                                .on_click(move |_, _, cx| cx.open_url(url)),
                        ),
                    )
                },
            );
    }
    list.when(check.platform == LaunchPlatform::Gdk, |list| {
        list.child(
            detail(colors, t!("LaunchPrereq.issueUwpDependencies.gdkWarning"))
                .debug_selector(|| "prereq-gdk-warning".to_string()),
        )
    })
}

fn format_uwp_dependency_issue_reason(
    dependency: &crate::utils::mc_dependency::MissingUwpDependency,
) -> SharedString {
    match &dependency.issue_kind {
        crate::utils::mc_dependency::UwpDependencyIssueKind::Missing => {
            t!("LaunchPrereq.issueUwpDependencies.reasonMissing")
        }
        crate::utils::mc_dependency::UwpDependencyIssueKind::VersionMismatch {
            installed_version: Some(installed_version),
            required_version,
        } => t!(
            "LaunchPrereq.issueUwpDependencies.reasonVersionMismatch",
            current = installed_version,
            required = required_version
        ),
        crate::utils::mc_dependency::UwpDependencyIssueKind::VersionMismatch {
            installed_version: None,
            required_version,
        } => t!(
            "LaunchPrereq.issueUwpDependencies.reasonVersionUnknown",
            required = required_version
        ),
    }
}
fn status_banner(
    colors: &ThemeColors,
    icon_path: &'static str,
    background: Hsla,
    foreground: Hsla,
    message: SharedString,
) -> AnyElement {
    Tooltip::new(message.clone())
        .attach(
            div()
                .id(icon_path)
                .flex_none()
                .rounded(px(10.))
                .bg(background)
                .border_1()
                .border_color(Hsla {
                    a: 0.14,
                    ..foreground
                })
                .px(px(14.))
                .py(px(12.))
                .flex()
                .items_start()
                .gap(px(10.))
                .child(svg().path(icon_path).size(px(16.)).text_color(foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(12.))
                        .line_height(relative(1.45))
                        .text_color(if foreground.a < 0.99 {
                            colors.text_primary
                        } else {
                            foreground
                        })
                        .line_clamp(3)
                        .child(message),
                ),
        )
        .into_any_element()
}

fn operation_label(operation: LaunchPrereqOperation, _i18n: &I18n) -> SharedString {
    match operation {
        LaunchPrereqOperation::Checking => t!("LaunchPrereq.operation.checking"),
        LaunchPrereqOperation::OpeningDeveloperSettings => {
            t!("LaunchPrereq.operation.openingDeveloperSettings")
        }
        LaunchPrereqOperation::EnablingDeveloperMode => {
            t!("LaunchPrereq.operation.enablingDeveloperMode")
        }
        LaunchPrereqOperation::InstallingUwpDependencies => {
            t!("LaunchPrereq.operation.installingUwpDependencies")
        }
        LaunchPrereqOperation::InstallingGameInput => {
            t!("LaunchPrereq.operation.installingGameInput")
        }
        LaunchPrereqOperation::InstallingWindowsAppSdk => {
            t!("LaunchPrereq.operation.installingWindowsAppSdk")
        }
    }
}
