//! The shared runtime preflight/setup surface. All installed state comes from
//! read-only detection and the ordinary task manager, never from animation.
use crate::core::linux_runtime::RuntimeComponentStatus;
use crate::tasks::task_manager::TaskSnapshot;
use crate::ui::components::tooltip::Tooltip;
use crate::ui::components::{button, modal, progress, scroll::ScrollableElement as _};
use crate::ui::hooks::use_linux_runtime::{
    authorize_and_install, can_authorize_install, cancel, dismiss, open_proton_gdk_settings,
    recheck, toggle_assets, toggle_details,
};
use crate::ui::state::linux_runtime::{LinuxRuntimeState, LinuxRuntimeStatus};
use crate::ui::theme::ThemeColors;
use crate::ui::views::tasks::task_stage_text;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub fn render(state: &LinuxRuntimeState, c: &ThemeColors) -> AnyElement {
    if !state.visible {
        return Empty {}.into_any_element();
    }
    let busy = state.status == LinuxRuntimeStatus::Installing;
    let checking = state.status == LinuxRuntimeStatus::Checking;
    let active_host = state
        .host_snapshot
        .as_ref()
        .is_some_and(|host| state.install_task_id.as_deref() == Some(host.id.as_ref()));
    let waiting_authorization = active_host
        && state.host_snapshot.as_ref().is_some_and(|host| {
            host.stage == crate::tasks::TaskStage::AWAITING_LINUX_AUTHORIZATION
        });
    let ready = state.status == LinuxRuntimeStatus::Ready;
    let check = state.check.as_ref();
    let plan = check.map(|check| &check.setup);
    let download_failed = state.runner_snapshot.as_ref().is_some_and(|task| {
        task.status.as_ref() == "error"
            && task.stage == crate::tasks::TaskStage::DOWNLOADING_PROTON_GDK
    });

    let subtitle = match state.status {
        LinuxRuntimeStatus::Checking => t!("LinuxRuntime.checking"),
        LinuxRuntimeStatus::Installing if state.cancel_requested => {
            t!("LinuxRuntime.setup_stopping")
        }
        LinuxRuntimeStatus::Installing => t!("LinuxRuntime.setup_working"),
        LinuxRuntimeStatus::Ready => t!("LinuxRuntime.setup_ready"),
        LinuxRuntimeStatus::Error => t!("LinuxRuntime.error"),
        _ => t!("LinuxRuntime.setup_missing"),
    };
    let mut body = div().flex().flex_col().gap(px(12.));
    if let Some(check) = check {
        if let Some(source) = check.setup.selected {
            body = body.child(div().text_size(px(12.)).text_color(c.text_secondary).child(
                SharedString::from(format!(
                    "{} · {}",
                    check.distribution_name,
                    source.display_name()
                )),
            ));
        } else {
            body = body.child(
                div()
                    .text_size(px(12.))
                    .text_color(c.text_secondary)
                    .child(SharedString::from(check.distribution_name.to_string())),
            );
        }
    }

    if state.error_message.is_some() && !busy {
        body = body.child(div().text_size(px(13.)).text_color(c.danger).child(
            if download_failed {
                t!("LinuxRuntime.setup_download_failed")
            } else {
                t!("LinuxRuntime.setup_retry_hint")
            },
        ));
    }
    if busy || state.steps_total > 0 {
        let steps = state.steps_total.max(1);
        let ratio = state.steps_done.min(steps) as f32 / steps as f32;
        let mut steps_box = div()
            .id("linux-setup-overall")
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("LinuxRuntime.setup_progress")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(c.text_secondary)
                            .text_size(px(12.))
                            .child(t!(
                                "LinuxRuntime.setup_steps",
                                done = state.steps_done,
                                total = steps
                            )),
                    ),
            )
            .child(progress::meter(c, ratio, px(6.)));
        if let Some(snapshot) = state.host_snapshot.as_ref() {
            steps_box = steps_box.child(task_row(
                c,
                t!("LinuxRuntime.setup_system"),
                snapshot,
                false,
                false,
                false,
            ));
        }
        if let Some(snapshot) = state.runner_snapshot.as_ref() {
            steps_box = steps_box.child(task_row(
                c,
                "Proton-GDK".into(),
                snapshot,
                false,
                false,
                false,
            ));
            if !state.children.is_empty() {
                let finished = state
                    .children
                    .iter()
                    .filter(|s| s.status.as_ref() == "completed")
                    .count();
                let bytes = state.children.iter().try_fold((0_u64, 0_u64), |acc, s| {
                    Some((
                        acc.0.saturating_add(s.done.min(s.total?)),
                        acc.1.saturating_add(s.total?),
                    ))
                });
                steps_box = steps_box.child(
                    button::command(c, "linux-setup-assets-toggle", false)
                        .justify_between()
                        .w_full()
                        .child(div().text_size(px(12.)).child(t!(
                            "LinuxRuntime.setup_files",
                            done = finished,
                            total = state.children.len()
                        )))
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .when_some(
                                    bytes.filter(|(_, total)| *total > 0),
                                    |row, (done, total)| {
                                        row.child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(c.text_secondary)
                                                .child(format!(
                                                    "{:.0}%",
                                                    100. * done as f64 / total as f64
                                                )),
                                        )
                                    },
                                )
                                .child(
                                    svg()
                                        .path(if state.expanded {
                                            lucide_gpui::icon!(chevron_up)
                                        } else {
                                            lucide_gpui::icon!(chevron_down)
                                        })
                                        .size(px(14.))
                                        .text_color(c.text_secondary),
                                ),
                        )
                        .on_click(|_, _, cx| toggle_assets(cx)),
                );
                if let Some((done, total)) = bytes.filter(|(_, total)| *total > 0) {
                    steps_box =
                        steps_box.child(progress::meter(c, done as f32 / total as f32, px(4.)));
                }
                if state.expanded {
                    steps_box =
                        steps_box.child(div().pl(px(12.)).flex().flex_col().gap(px(8.)).children(
                            state.children.iter().map(|child| {
                                task_row(
                                    c,
                                    SharedString::new(child.title.clone()),
                                    child,
                                    state.details_expanded,
                                    snapshot.status.as_ref() == "error",
                                    true,
                                )
                            }),
                        ));
                }
            }
        }
        if busy && active_host && state.cancel_requested {
            steps_box =
                steps_box.child(div().text_size(px(12.)).text_color(c.text_secondary).child(
                    if waiting_authorization {
                        t!("LinuxRuntime.setup_cancel_authorization")
                    } else {
                        t!("LinuxRuntime.setup_cancel_after_package")
                    },
                ));
        }
        if busy && state.install_task_id.is_none() {
            steps_box = steps_box.child(
                div()
                    .text_size(px(12.))
                    .text_color(c.text_secondary)
                    .child(t!("LinuxRuntime.setup_verifying")),
            );
        }
        body = body.child(steps_box);
    }

    if !busy && !checking && state.steps_total == 0 {
        if let Some(check) = check {
            let runtime_count = check
                .components
                .iter()
                .filter(|component| component.required && !is_host_component(component.name))
                .count();
            let host_count = check
                .components
                .iter()
                .filter(|component| component.required && is_host_component(component.name))
                .count();
            let host_ready = check
                .components
                .iter()
                .filter(|component| {
                    component.required
                        && is_host_component(component.name)
                        && component.status == RuntimeComponentStatus::Present
                })
                .count();
            let runtime_missing = check.components.iter().any(|component| {
                component.required
                    && !is_host_component(component.name)
                    && matches!(
                        component.status,
                        RuntimeComponentStatus::Missing | RuntimeComponentStatus::Incompatible
                    )
            });
            let has_bundle = check.setup.bundle.is_some();
            let fixed = check.setup.selected
                == Some(crate::core::linux_runtime::ProtonGdkSource::RoundMcDev);
            let runtime_status = if has_bundle {
                t!("LinuxRuntime.setup_runtime_pending")
            } else if runtime_missing {
                t!("LinuxRuntime.setup_manual")
            } else {
                t!("LinuxRuntime.component_present")
            };
            let runtime_subtitle = if has_bundle && fixed {
                t!(
                    "LinuxRuntime.setup_bundle_components",
                    count = runtime_count.max(1)
                )
            } else if has_bundle {
                t!(
                    "LinuxRuntime.setup_selected_components",
                    count = runtime_count.max(1)
                )
            } else {
                t!("LinuxRuntime.setup_runtime_inspection")
            };
            let host_status = if check.setup.host.is_some() {
                t!("LinuxRuntime.setup_host_authorization")
            } else if host_count > host_ready {
                if check
                    .setup
                    .manual
                    .iter()
                    .any(|name| is_host_component(name))
                {
                    t!("LinuxRuntime.setup_manual")
                } else {
                    t!("LinuxRuntime.component_unknown")
                }
            } else {
                t!("LinuxRuntime.component_present")
            };
            body = body.child(
                div()
                    .rounded(px(10.))
                    .bg(c.surface)
                    .px(px(12.))
                    .py(px(4.))
                    .flex()
                    .flex_col()
                    .child(group_row(
                        c,
                        lucide_gpui::icon!(package),
                        t!("LinuxRuntime.setup_game_runtime"),
                        runtime_subtitle,
                        runtime_status,
                        if has_bundle || runtime_missing {
                            c.stat_orange_text
                        } else {
                            c.stat_green_text
                        },
                    ))
                    .when(host_count > 0 || check.setup.host.is_some(), |panel| {
                        panel.child(div().border_t_1().border_color(c.border).child(group_row(
                            c,
                            lucide_gpui::icon!(shield_check),
                            t!("LinuxRuntime.setup_system"),
                            t!(
                                "LinuxRuntime.setup_host_count",
                                ready = host_ready,
                                total = host_count
                            ),
                            host_status,
                            if host_count == host_ready && check.setup.host.is_none() {
                                c.stat_green_text
                            } else if check.setup.host.is_some() {
                                c.stat_orange_text
                            } else {
                                c.text_secondary
                            },
                        )))
                    }),
            );
            if check.setup.host.is_none() && check.setup.bundle.is_some() {
                body = body.child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.text_secondary)
                        .child(t!("LinuxRuntime.runtime_security")),
                );
            }
        }
    }
    if let Some(plan) = plan.filter(|_| !busy && !ready) {
        if let Some(host) = plan.host.as_ref() {
            // Show exactly the packages and command before user chooses the
            // action. pkexec still requires the normal system authorization.
            body = body.child(
                div()
                    .rounded(px(9.))
                    .bg(c.surface)
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.))
                            .child(t!(
                                "LinuxRuntime.setup_system_plan",
                                count = host.packages.len()
                            )),
                    )
                    .child(
                        div().text_size(px(12.)).child(
                            host.packages
                                .iter()
                                .map(AsRef::<str>::as_ref)
                                .collect::<Vec<_>>()
                                .join(", "),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(c.text_secondary)
                            .child(host.command_preview()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(t!("LinuxRuntime.setup_permission")),
                    ),
            );
        }
        if !plan.manual.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.stat_orange_text)
                            .child(t!("LinuxRuntime.setup_manual")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(plan.manual.join(", ")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(t!("LinuxRuntime.setup_manual_hint")),
                    ),
            );
        }
    }
    if check.is_some() || state.error_message.is_some() || !state.children.is_empty() {
        body = body.child(
            button::ghost_control(c, "linux-setup-details")
                .justify_between()
                .w_full()
                .child(t!("LinuxRuntime.setup_details"))
                .child(
                    svg()
                        .path(if state.details_expanded {
                            lucide_gpui::icon!(chevron_up)
                        } else {
                            lucide_gpui::icon!(chevron_down)
                        })
                        .size(px(14.))
                        .text_color(c.text_secondary),
                )
                .on_click(|_, _, cx| toggle_details(cx)),
        );
    }
    if state.details_expanded {
        if let Some(check) = check {
            let mut rows = check.components.iter().collect::<Vec<_>>();
            rows.sort_by_key(|component| {
                (
                    !component.required,
                    !matches!(
                        component.status,
                        RuntimeComponentStatus::Missing | RuntimeComponentStatus::Incompatible
                    ),
                )
            });
            body =
                body.child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if busy {
                            t!("LinuxRuntime.setup_detected_before")
                        } else {
                            t!("LinuxRuntime.components_title")
                        }),
                )
                .child(div().flex().flex_col().children(
                    rows.into_iter().enumerate().map(|(i, component)| {
                        div()
                            .py(px(7.))
                            .when(i > 0, |row| row.border_t_1().border_color(c.border))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .min_w(px(0.))
                            .child(
                                svg()
                                    .path(match component.status {
                                        RuntimeComponentStatus::Present => {
                                            lucide_gpui::icon!(circle_check)
                                        }
                                        RuntimeComponentStatus::Missing
                                        | RuntimeComponentStatus::Incompatible => {
                                            lucide_gpui::icon!(circle_alert)
                                        }
                                        _ => lucide_gpui::icon!(info),
                                    })
                                    .size(px(15.))
                                    .flex_none()
                                    .text_color(status_color(c, component.status)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div().text_size(px(13.)).truncate().child(component.name),
                                    )
                                    .when(
                                        state.details_expanded && !component.detail.is_empty(),
                                        |col| {
                                            col.child(
                                                Tooltip::new(SharedString::from(
                                                    component.detail.clone(),
                                                ))
                                                .attach(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "linux-setup-component-{}",
                                                            component.name
                                                        )))
                                                        .text_size(px(11.))
                                                        .text_color(c.text_muted)
                                                        .truncate()
                                                        .child(SharedString::from(
                                                            component.detail.clone(),
                                                        )),
                                                ),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(status_color(c, component.status))
                                    .child(component_status_text(component.status)),
                            )
                    }),
                ));
            body = body.child(
                div()
                    .text_size(px(11.))
                    .text_color(c.text_muted)
                    .child(t!("LinuxRuntime.components_hint")),
            );
        }
        // The parent workflow and its failing child can carry the same network
        // error. Display the concrete failure exactly once.
        if !state
            .children
            .iter()
            .any(|child| child.status.as_ref() == "error")
        {
            if let Some(reason) = state.error_message.as_ref().cloned().or_else(|| {
                check
                    .and_then(|check| check.missing_reason.clone())
                    .map(SharedString::new)
            }) {
                body = body.child(
                    div()
                        .text_size(px(11.))
                        .text_color(c.text_secondary)
                        .child(reason),
                );
            }
        }
    }
    if !busy && !ready && !checking {
        body = body.child(
            div()
                .text_size(px(12.))
                .text_color(c.text_muted)
                .child(t!("LinuxRuntime.setup_reopen_hint")),
        );
    }

    let later = if busy {
        button::primary_button(c, "linux-setup-later", t!("LinuxRuntime.setup_background"))
            .on_click(|_, _, cx| dismiss(cx))
    } else if ready {
        button::ghost_control(c, "linux-setup-later")
            .child(t!("LinuxRuntime.recheck"))
            .on_click(|_, _, cx| recheck(cx))
    } else {
        button::secondary_button(
            c,
            "linux-setup-later",
            if busy {
                t!("LinuxRuntime.setup_background")
            } else {
                t!("LinuxRuntime.later")
            },
        )
        .on_click(|_, _, cx| dismiss(cx))
    };
    let can_install = can_authorize_install(state);
    let primary = if busy && state.cancel_requested {
        button::disabled_command(c, t!("LinuxRuntime.setup_stopping"), false, false)
            .into_any_element()
    } else if busy {
        button::secondary_button(
            c,
            "linux-setup-primary",
            if active_host {
                t!("LinuxRuntime.setup_stop_after_package")
            } else {
                t!("LinuxRuntime.setup_cancel")
            },
        )
        .on_click(|_, _, cx| cancel(cx))
        .into_any_element()
    } else if ready {
        button::primary_button(c, "linux-setup-primary", t!("LinuxRuntime.setup_done"))
            .on_click(|_, _, cx| dismiss(cx))
            .into_any_element()
    } else if checking {
        button::disabled_command(c, t!("LinuxRuntime.checking_action"), true, false)
            .into_any_element()
    } else if can_install {
        button::primary_button(
            c,
            "linux-setup-primary",
            if download_failed {
                t!("LinuxRuntime.setup_retry_download")
            } else if state.status == LinuxRuntimeStatus::Error {
                t!("LinuxRuntime.setup_retry")
            } else {
                t!("LinuxRuntime.setup_install")
            },
        )
        .on_click(|_, _, cx| authorize_and_install(cx))
        .into_any_element()
    } else {
        button::primary_button(c, "linux-setup-primary", t!("LinuxRuntime.open_settings"))
            .on_click(|_, _, cx| open_proton_gdk_settings(cx))
            .into_any_element()
    };

    let (left, right) = if busy {
        (primary, later.into_any_element())
    } else {
        (later.into_any_element(), primary)
    };
    let surface = modal::surface(c.paper, c.border, px(620.), px(500.), px(18.))
        .id("linux-setup-dialog")
        .shadow_lg()
        .child(
            div()
                .id("linux-setup-heading")
                .flex_none()
                .px(px(20.))
                .pt(px(19.))
                .pb(px(14.))
                .border_b_1()
                .border_color(c.border)
                .flex()
                .items_start()
                .gap(px(12.))
                .child(
                    div()
                        .size(px(38.))
                        .flex_none()
                        .rounded(px(11.))
                        .bg(c.surface)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(if ready {
                                    lucide_gpui::icon!(circle_check)
                                } else {
                                    lucide_gpui::icon!(package)
                                })
                                .size(px(20.))
                                .text_color(if ready { c.stat_green_text } else { c.accent }),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::BOLD)
                                .child(t!("LinuxRuntime.setup_title")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(c.text_secondary)
                                .child(subtitle),
                        ),
                )
                .child(
                    button::IconButton::new("linux-setup-close", lucide_gpui::icon!(x))
                        .icon_color(c.text_secondary)
                        .icon_size(15.)
                        .size(px(30.))
                        .rounded_full()
                        .bg(c.surface)
                        .hover_fill(c.surface_hover)
                        .flex_none()
                        .on_click(|_, _, cx| dismiss(cx)),
                ),
        )
        .child(
            div()
                .id("linux-setup-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .scrollbar_width(px(6.))
                .px(px(20.))
                .py(px(14.))
                .child(body),
        )
        .child(
            div()
                .id("linux-setup-footer")
                .flex_none()
                .px(px(20.))
                .py(px(13.))
                .border_t_1()
                .border_color(c.border)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .when(!busy && !checking && !ready, |row| {
                    row.child(
                        button::ghost_control(c, "linux-setup-recheck")
                            .child(t!("LinuxRuntime.recheck"))
                            .on_click(|_, _, cx| recheck(cx)),
                    )
                })
                .child(left)
                .child(right),
        );
    modal::layer(surface, c.backdrop)
}

fn is_host_component(name: &str) -> bool {
    matches!(name, "Python" | "tar" | "glibc (32-bit)")
}
fn group_row(
    c: &ThemeColors,
    icon: &'static str,
    title: SharedString,
    subtitle: SharedString,
    status: SharedString,
    color: Hsla,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .py(px(9.))
        .min_w(px(0.))
        .child(
            svg()
                .path(icon)
                .size(px(17.))
                .text_color(c.text_secondary)
                .flex_none(),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.text_secondary)
                        .child(subtitle),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(color)
                .child(status),
        )
}
fn status_color(c: &ThemeColors, status: RuntimeComponentStatus) -> Hsla {
    match status {
        RuntimeComponentStatus::Present => c.stat_green_text,
        RuntimeComponentStatus::Missing | RuntimeComponentStatus::Incompatible => {
            c.stat_orange_text
        }
        _ => c.text_secondary,
    }
}
pub(crate) fn component_status_text(status: RuntimeComponentStatus) -> SharedString {
    use RuntimeComponentStatus::*;
    match status {
        Present => t!("LinuxRuntime.component_present"),
        Missing => t!("LinuxRuntime.component_missing"),
        Incompatible => t!("LinuxRuntime.component_incompatible"),
        Unknown => t!("LinuxRuntime.component_unknown"),
        Optional => t!("LinuxRuntime.component_optional"),
    }
}
fn task_row(
    c: &ThemeColors,
    name: SharedString,
    snapshot: &TaskSnapshot,
    show_error: bool,
    sibling_failed: bool,
    asset: bool,
) -> AnyElement {
    let complete = snapshot.status.as_ref() == "completed";
    let failed = snapshot.status.as_ref() == "error";
    let status = match snapshot.status.as_ref() {
        "completed" => t!("LinuxRuntime.setup_step_done"),
        "error" => t!("Tasks.status.error"),
        "cancelled" if sibling_failed => t!("LinuxRuntime.setup_not_continued"),
        "cancelled" => t!("Tasks.status.cancelled"),
        "queued" => t!("Tasks.status.queued"),
        "paused" => t!("Tasks.status.paused"),
        "pausing" => t!("Tasks.status.pausing"),
        "cancelling" => t!("Tasks.status.cancelling"),
        _ => task_stage_text(&snapshot.stage),
    };
    let status = if asset && snapshot.status.as_ref() == "running" {
        if let Some(percent) = snapshot.percent.filter(|p| p.is_finite()) {
            t!(
                "LinuxRuntime.setup_task_percent",
                status = status.as_ref(),
                percent = format!("{:.0}", percent.clamp(0., 100.))
            )
        } else {
            status
        }
    } else {
        status
    };
    div()
        .id(SharedString::from(format!(
            "linux-setup-task-{}",
            snapshot.id
        )))
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(13.))
                        .child(name),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(if complete {
                            c.stat_green_text
                        } else if failed {
                            c.danger
                        } else {
                            c.text_secondary
                        })
                        .child(status),
                ),
        )
        .when_some(snapshot.percent, |row, percent| {
            row.child(progress::meter(c, (percent / 100.0) as f32, px(4.)))
        })
        .when_some(
            snapshot.message.as_ref().filter(|_| failed && show_error),
            |row, message| {
                row.child(
                    div()
                        .text_color(c.danger)
                        .text_size(px(11.))
                        .child(SharedString::new(message.clone())),
                )
            },
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{
        TaskStage,
        task_manager::{TaskType, TaskVisibility},
    };
    use crate::ui::state::{i18n::I18n, theme::ThemeState};
    use std::sync::Arc;

    fn fixture(
        id: &str,
        title: &str,
        done: u64,
        total: u64,
        status: &str,
        parent: Option<&str>,
    ) -> Arc<TaskSnapshot> {
        Arc::new(TaskSnapshot {
            id: id.into(),
            title: title.into(),
            detail: None,
            stage: TaskStage::DOWNLOADING_PROTON_GDK,
            total: Some(total),
            done,
            speed_bytes_per_sec: 0.,
            eta: "unknown".into(),
            percent: Some(100. * done as f64 / total as f64),
            status: status.into(),
            cancel_requested: false,
            message: (status == "error").then(|| Arc::from("Fixture failure")),
            supports_pause: false,
            visualization: None,
            started_at_unix: 1,
            last_update_unix: 1,
            sequence: 1,
            visibility: TaskVisibility::Visible,
            parent_id: parent.map(Arc::from),
            task_type: if parent.is_some() {
                TaskType::Transfer
            } else {
                TaskType::Workflow
            },
            generic_title: false,
        })
    }
    struct Probe;
    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let c = cx.global::<ThemeState>().colors(window.animation_time());
            let state = cx.global::<LinuxRuntimeState>();
            div().size_full().child(super::render(state, &c))
        }
    }
    #[gpui::test]
    fn setup_modal_keeps_header_and_actions_fixed_when_assets_expand(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            let mut state = LinuxRuntimeState::default();
            state.status = LinuxRuntimeStatus::Installing;
            state.visible = true;
            state.steps_total = 3;
            state.steps_done = 1;
            state.install_task_id = Some("runtime".into());
            state.runner_snapshot = Some(fixture("runtime", "Proton-GDK", 0, 1, "running", None));
            state.children = vec![
                fixture(
                    "done",
                    "GamePatch.zip",
                    10,
                    10,
                    "completed",
                    Some("runtime"),
                ),
                fixture(
                    "download",
                    "GDK-Proton-xuser.tar.gz",
                    40,
                    90,
                    "running",
                    Some("runtime"),
                ),
                fixture(
                    "failed",
                    "Proton-Launch-umu.tar.gz",
                    10,
                    100,
                    "error",
                    Some("runtime"),
                ),
                fixture(
                    "queued",
                    "GameRunningFixKit.tar.gz",
                    0,
                    10,
                    "queued",
                    Some("runtime"),
                ),
            ];
            cx.set_global(state);
        });
        let (_, visual) = cx.add_window_view(|_, cx| {
            cx.observe_global::<LinuxRuntimeState>(|_, cx| cx.notify())
                .detach();
            Probe
        });
        for viewport in [size(px(1069.), px(660.)), size(px(420.), px(480.))] {
            visual.simulate_resize(viewport);
            visual.run_until_parked();
            let dialog = visual
                .debug_bounds("linux-setup-dialog")
                .expect("configuration dialog");
            let head = visual
                .debug_bounds("linux-setup-heading")
                .expect("fixed heading");
            let footer = visual
                .debug_bounds("linux-setup-footer")
                .expect("fixed footer");
            let button = visual
                .debug_bounds("linux-setup-assets-toggle")
                .expect("assets toggle");
            assert!(dialog.size.width <= viewport.width && dialog.size.height <= viewport.height);
            assert!(head.bottom() <= footer.top());
            assert!(visual.debug_bounds("linux-setup-task-done").is_none());
            visual.simulate_click(button.center(), Modifiers::none());
            visual.run_until_parked();
            assert_eq!(visual.debug_bounds("linux-setup-heading"), Some(head));
            assert_eq!(visual.debug_bounds("linux-setup-footer"), Some(footer));
            assert!(visual.debug_bounds("linux-setup-task-done").is_some());
            assert!(visual.debug_bounds("linux-setup-task-failed").is_some());
            visual.simulate_click(button.center(), Modifiers::none());
            visual.run_until_parked();
            assert!(visual.debug_bounds("linux-setup-task-done").is_none());
        }
        let later = visual
            .debug_bounds("linux-setup-later")
            .expect("background action");
        visual.simulate_click(later.center(), Modifiers::none());
        visual.run_until_parked();
        visual.update(|_, cx| {
            let state = cx.global::<LinuxRuntimeState>();
            assert!(!state.visible);
            assert_eq!(state.status, LinuxRuntimeStatus::Installing);
        });
    }
}
