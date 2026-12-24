use super::*;

fn heading(label: SharedString) -> Div {
    div()
        .min_w(px(0.))
        .text_size(px(20.))
        .line_height(px(25.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

fn group(c: &ThemeColors) -> Div {
    v_stack()
        .w_full()
        .rounded(px(15.))
        .bg(c.paper)
        .border_1()
        .border_color(c.border)
}

pub(super) fn microsoft(state: &RenderState, c: &ThemeColors) -> AnyElement {
    let active_account = state.snapshot.active_account_id.as_deref();
    let mut rows: Vec<_> = state.rows.iter().collect();
    // Stable sort keeps the saved order except for promoting the current account.
    rows.sort_by_key(|row| active_account != Some(row.profile.xuid.as_str()));
    // Microsoft sign-in is a semantic action; do not paint it with the user's game accent.
    let action_colors = c.system_actions();
    let add = actions::button_with_hover(
        "add-xbox-account",
        Action::Login,
        state,
        &action_colors,
        state.interactive(),
        0.45,
        Some(action_colors.accent_hover),
    )
    .h(px(36.))
    .flex_shrink_0()
    .px(px(15.))
    .rounded(px(11.))
    .bg(action_colors.accent)
    .text_color(action_colors.btn_primary_text)
    .font_weight(FontWeight::MEDIUM)
    .child(icon(
        lucide_gpui::icon!(plus),
        action_colors.btn_primary_text,
        15.,
    ))
    .child(t!("Auth.add_account"))
    .relative()
    .child(crate::ui::onboarding::targets::observe(
        crate::ui::onboarding::targets::Target::AccountAdd,
    ));
    let content = if rows.is_empty() {
        group(c).child(
            div()
                .px(px(20.))
                .py(px(20.))
                .text_size(px(13.))
                .text_color(c.text_secondary)
                .child(t!("Auth.signed_out_hint")),
        )
    } else {
        group(c).children(
            rows.iter()
                .enumerate()
                .map(|(i, row)| account(row, state, c, i != 0)),
        )
    };
    v_stack()
        .w_full()
        .gap(px(12.))
        .child(
            h_stack()
                .w_full()
                .min_w(px(0.))
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(heading(t!("Auth.microsoft_xbox")))
                .child(add),
        )
        .child(content)
        .when(
            !state.device_login_dialog_open
                && state.snapshot.phase == AuthPhase::Error
                && state.feedback.is_none(),
            |view| {
                view.child(
                    div().text_size(px(13.)).text_color(c.danger).child(
                        state
                            .snapshot
                            .error
                            .clone()
                            .unwrap_or_else(|| t!("Auth.login_error").to_string()),
                    ),
                )
            },
        )
        .when(
            !state.device_login_dialog_open && !state.interactive(),
            |view| view.child(login::busy(state, c)),
        )
        .when_some(state.feedback.as_ref(), |root, message| {
            root.child(
                div()
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .text_color(c.danger)
                    .child(message.clone()),
            )
        })
        .into_any_element()
}

pub(super) fn launcher(
    c: &ThemeColors,
    hovered: Option<AppRoute>,
    page: WeakEntity<AccountPage>,
) -> AnyElement {
    v_stack()
        .w_full()
        .gap(px(12.))
        .child(heading(t!("Settings.tabs.launcher")))
        .child(
            group(c)
                .child(launcher_link(
                    "account-tasks",
                    t!("Tasks.title"),
                    lucide_gpui::icon!(list_checks),
                    AppRoute::Tasks,
                    c,
                    false,
                    hovered,
                    page.clone(),
                ))
                .child(launcher_link(
                    "account-settings",
                    t!("Sidebar.settings"),
                    lucide_gpui::icon!(settings),
                    AppRoute::Settings,
                    c,
                    true,
                    hovered,
                    page,
                ))
                .child(notifications_link(c)),
        )
        .into_any_element()
}

fn local(row: &Row) -> bool {
    crate::core::bedrock_auth::is_system_local_account(&row.profile.xuid)
}

fn launcher_link(
    id: &'static str,
    label: SharedString,
    path: &'static str,
    route: AppRoute,
    c: &ThemeColors,
    divided: bool,
    hovered: Option<AppRoute>,
    page: WeakEntity<AccountPage>,
) -> Stateful<Div> {
    let affordance = c.system_actions().accent_text;
    h_stack()
        .id(id)
        .h(px(64.))
        .px(px(19.))
        .gap(px(12.))
        .items_center()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if hovered == Some(route) {
            affordance
        } else {
            c.text_primary
        })
        // Match the inside of the 15 px group radius. A parent's rounded
        // outline alone doesn't mask the square child hover quad on GPUI.
        .when(divided, |row| row.border_t_1().border_color(c.border))
        .when(!divided, |row| row.rounded_t(px(14.)))
        .cursor_pointer()
        .tab_index(0)
        .on_hover(move |hovered, _, cx| {
            let _ = page.update(cx, |page, cx| {
                if *hovered && page.launcher_hover != Some(route) {
                    page.launcher_hover = Some(route);
                    cx.notify();
                } else if !*hovered && page.launcher_hover == Some(route) {
                    page.launcher_hover = None;
                    cx.notify();
                }
            });
        })
        .hover(|style| style.bg(c.surface).text_color(affordance))
        .active(|style| style.bg(c.surface_hover).text_color(affordance))
        .focus_visible(|style| style.bg(c.surface).text_color(affordance).underline())
        .child(icon(path, c.text_secondary, 18.))
        .child(label)
        .child(div().flex_1().min_w(px(0.)))
        .child(icon(
            lucide_gpui::icon!(chevron_right),
            c.text_secondary,
            16.,
        ))
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                cx.stop_propagation();
                navigation::set_route(cx, route);
            }
        })
}

fn notifications_link(c: &ThemeColors) -> Stateful<Div> {
    let ink = c.system_actions().accent_text;
    h_stack()
        .id("account-notifications")
        .h(px(64.))
        .px(px(19.))
        .gap(px(12.))
        .items_center()
        .rounded_b(px(14.))
        .text_size(px(14.))
        .text_color(c.text_primary)
        .border_t_1()
        .border_color(c.border)
        .tab_index(0)
        .cursor_pointer()
        .hover(|style| style.bg(c.surface).text_color(ink))
        .active(|style| style.bg(c.surface_hover).text_color(ink))
        .focus_visible(|style| style.bg(c.surface).text_color(ink).underline())
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(t!("AccountNotifications.title")),
        )
        .child(
            h_stack()
                .gap(px(4.))
                .items_center()
                .text_size(px(13.))
                .text_color(ink)
                .child(t!("AccountNotifications.view"))
                .child(icon(lucide_gpui::icon!(chevron_right), ink, 14.)),
        )
        .on_click(|event, _, cx| {
            if event.standard_click() {
                cx.stop_propagation();
                crate::ui::main_window::chrome::show(
                    crate::ui::main_window::chrome::Panel::Notifications,
                    cx,
                );
            }
        })
}

fn account(row: &Row, state: &RenderState, c: &ThemeColors, divided: bool) -> AnyElement {
    let profile = &row.profile;
    let system = local(row);
    let name = if system && !profile.gamertag.is_empty() {
        &profile.gamertag
    } else {
        &profile.display_name
    };
    let (source_icon, source_label) = if system {
        (lucide_gpui::icon!(monitor), t!("Auth.system_account"))
    } else {
        (lucide_gpui::icon!(user_round), t!("Auth.managed_account"))
    };
    let active = state.snapshot.active_account_id.as_deref() == Some(profile.xuid.as_str());
    let enabled = state.interactive() && row.present;
    let confirming = state.pending_delete.as_deref() == Some(profile.xuid.as_str());
    let verifying = state.switching_to.as_deref() == Some(profile.xuid.as_str());
    let row_motion_id = SharedString::from(format!("xbox-account-row-motion-{}", profile.xuid));
    let status = if verifying {
        t!("Auth.switching_account")
    } else if active {
        t!("Auth.current_account")
    } else {
        t!("Auth.saved_account")
    };
    let line = h_stack()
        .min_w(px(0.))
        .h(px(74.))
        .items_center()
        .gap(px(12.))
        .child(avatar(Some(profile), c.text_primary, 40.))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(15.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(name.clone()),
                )
                .child(
                    h_stack()
                        .min_w(px(0.))
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(c.text_secondary)
                        .child(icon(source_icon, c.text_secondary, 13.))
                        .child(div().min_w(px(0.)).truncate().child(source_label))
                        .child("·")
                        .child(div().flex_none().child(status)),
                ),
        )
        .child(if verifying {
            div()
                .w(px(64.))
                .h(px(36.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(BusyIndicator {
                    id: "account-switch-spinner",
                    ink: c.accent_text,
                    edge: 17.,
                    reduced_motion: state.reduced_motion,
                })
                .into_any_element()
        } else if active && !system && crate::core::bedrock_auth::managed_game_running() {
            Tooltip::new(t!("Auth.revalidate_account"))
                .attach(
                    button(
                        SharedString::from(format!("refresh-xbox-account-{}", profile.xuid)),
                        Action::Switch(profile.xuid.clone()),
                        state,
                        c,
                        enabled,
                        0.45,
                    )
                    .w(px(64.))
                    .h(px(36.))
                    .flex_none()
                    .child(icon(
                        lucide_gpui::icon!(refresh_cw),
                        c.system_actions().accent_text,
                        17.,
                    )),
                )
                .into_any_element()
        } else if active && state.snapshot.phase != AuthPhase::Error {
            div()
                .w(px(64.))
                .h(px(36.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    lucide_gpui::icon!(check),
                    c.system_actions().accent_text,
                    17.,
                ))
                .into_any_element()
        } else {
            button(
                SharedString::from(format!("switch-xbox-account-{}", profile.xuid)),
                Action::Switch(profile.xuid.clone()),
                state,
                c,
                enabled,
                0.45,
            )
            .h(px(36.))
            .min_w(px(64.))
            .flex_shrink_0()
            .px(px(14.))
            .rounded(px(11.))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .bg(c.surface)
            .child(if active {
                t!("Auth.retry_login")
            } else {
                t!("Auth.switch_account")
            })
            .into_any_element()
        })
        .when(system, |line| line.child(div().w(px(36.)).flex_none()))
        .when(!system, |line| {
            line.child(
                Tooltip::new(t!("Auth.sign_out_account")).attach(
                    button(
                        SharedString::from(format!(
                            "request-xbox-account-removal-{}",
                            profile.xuid
                        )),
                        Action::RequestRemoval(profile.xuid.clone()),
                        state,
                        c,
                        enabled && !confirming,
                        0.45,
                    )
                    .size(px(36.))
                    .flex_none()
                    .child(icon(
                        lucide_gpui::icon!(log_out),
                        c.text_primary,
                        17.,
                    )),
                ),
            )
        });
    let item = v_stack()
        .id(SharedString::from(format!(
            "xbox-account-row-{}",
            profile.xuid
        )))
        .w_full()
        .px(px(19.))
        .when(divided, |row| row.border_t_1().border_color(c.border))
        .child(line)
        .when(confirming, |row| {
            row.child(
                h_stack()
                    .items_center()
                    .gap(px(10.))
                    .pb(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(c.text_secondary)
                            .child(t!("Auth.remove_session_note")),
                    )
                    .child(
                        button(
                            "cancel-xbox-account-removal",
                            Action::CancelDeletion,
                            state,
                            c,
                            enabled,
                            0.45,
                        )
                        .h(px(32.))
                        .flex_shrink_0()
                        .px(px(12.))
                        .bg(c.surface)
                        .child(t!("common.cancel")),
                    )
                    .child(
                        button(
                            "confirm-xbox-account-removal",
                            Action::ConfirmRemoval(profile.xuid.clone()),
                            state,
                            c,
                            enabled,
                            0.45,
                        )
                        .h(px(32.))
                        .flex_shrink_0()
                        .px(px(12.))
                        .bg(c.danger.opacity(0.12))
                        .text_color(c.danger)
                        .child(t!("Auth.confirm_sign_out")),
                    ),
            )
        });
    if row.opacity_animating {
        item.with_stable_sampled_animation(
            row_motion_id,
            AnimationProperty::opacity(0.0, 1.0),
            row.opacity,
            true,
        )
        .into_any_element()
    } else {
        item.into_any_element()
    }
}
