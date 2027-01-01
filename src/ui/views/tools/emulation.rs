use std::{sync::Arc, time::Duration};

use gpui::*;

use crate::{
    tasks::task_manager::{self, TaskSnapshot},
    ui::{components::{button, dialog, icon::themed_icon, progress, scroll::ScrollableElement as _, toast, tooltip::Tooltip}, state::diagnostics::DiagnosticsState, theme::ThemeColors},
    utils::mc_dependency::emulation::{self, Component, ComponentStatus, ConfiguredProvider, PreparedState},
};

#[derive(Default)]
pub(crate) struct State {
    rows: Vec<ComponentStatus>,
    checking: bool,
    check_failed: bool,
    active: Option<Job>,
    notice: Option<SharedString>,
    remove_confirmation: Option<(Component, &'static str)>,
    manager_scope: Option<&'static str>,
    page: ManagerPage,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ManagerPage {
    #[default]
    Overview,
    Details(Component),
    Guide,
}

pub(crate) const LAUNCH_SCOPE: &str = "launch-prereq-emulation";
pub(crate) const INSTANCE_SCOPE: &str = "diagnostics-instance-emulation";
pub(crate) const HOST_SCOPE: &str = "diagnostics-host-emulation";

pub(crate) fn is_open(scope: &'static str, cx: &App) -> bool {
    cx.has_global::<DiagnosticsState>() && cx.global::<DiagnosticsState>().emulation.manager_scope == Some(scope)
}

pub(crate) fn close(scope: &'static str, cx: &mut App) {
    if !is_open(scope, cx) { return; }
    cx.update_global(|state: &mut DiagnosticsState, _| {
        state.emulation.manager_scope = None;
        state.emulation.page = ManagerPage::Overview;
        state.emulation.remove_confirmation = None;
    });
}

pub(crate) fn back(scope: &'static str, cx: &mut App) {
    if !is_open(scope, cx) { return; }
    let state = &cx.global::<DiagnosticsState>().emulation;
    if state.remove_confirmation.is_some() {
        dismiss_remove(cx);
    } else if state.page != ManagerPage::Overview {
        navigate(scope, ManagerPage::Overview, cx);
    } else {
        close(scope, cx);
    }
}

fn navigate(scope: &'static str, page: ManagerPage, cx: &mut App) {
    if !is_open(scope, cx) { return; }
    cx.update_global(|state: &mut DiagnosticsState, _| {
        state.emulation.page = page;
        state.emulation.remove_confirmation = None;
    });
}

fn open(scope: &'static str, cx: &mut App) {
    if !supported() { return; }
    cx.update_global(|state: &mut DiagnosticsState, _| {
        state.emulation.manager_scope = Some(scope);
        state.emulation.page = ManagerPage::Overview;
        state.emulation.remove_confirmation = None;
    });
    refresh(cx);
}

struct Job {
    component: Component,
    id: String,
    snapshot: Option<Arc<TaskSnapshot>>,
    cancel_requested: bool,
    removing: bool,
}

pub(crate) fn supported() -> bool {
    emulation::supported()
}

pub(crate) fn refresh(cx: &mut App) {
    if !supported() { return; }
    let start = cx.update_global(|state: &mut DiagnosticsState, _| {
        let state = &mut state.emulation;
        if state.checking || state.active.is_some() { return false; }
        state.checking = true;
        state.check_failed = false;
        state.remove_confirmation = None;
        true
    });
    if !start { return; }
    cx.spawn(async move |cx| {
        read_rows(cx).await;
    }).detach();
}

async fn read_rows(cx: &mut AsyncApp) {
    let result = crate::tasks::runtime::blocking::run_io(emulation::inspect).await;
    let _ = cx.update_global(|state: &mut DiagnosticsState, _| {
        let state = &mut state.emulation;
        state.checking = false;
        match result {
            Ok(rows) => {
                state.rows = rows;
                state.check_failed = false;
            }
            Err(error) => {
                tracing::warn!(%error, "Could not inspect Windows-on-ARM emulation components");
                state.check_failed = true;
            }
        }
    });
}

fn start(component: Component, removing: bool, cx: &mut App) {
    if !supported() { return; }
    let state = &cx.global::<DiagnosticsState>().emulation;
    if state.checking || state.active.is_some() { return; }
    let result = if removing { emulation::start_remove(component) } else { emulation::start_prepare(component) };
    cx.update_global(|state: &mut DiagnosticsState, _| state.emulation.remove_confirmation = None);
    match result {
        Ok(id) => {
            cx.update_global(|state: &mut DiagnosticsState, _| {
                state.emulation.notice = None;
                state.emulation.active = Some(Job {
                    component, id: id.clone(), snapshot: None, cancel_requested: false, removing,
                });
            });
            cx.spawn(async move |cx| {
                let mut sequence = None;
                let notice = loop {
                    let Some(snapshot) = task_manager::snapshot_arc(&id) else {
                        break Some(t!("LaunchPrereq.emulation.taskUnknown"));
                    };
                    if sequence != Some(snapshot.sequence) {
                        sequence = Some(snapshot.sequence);
                        if cx.update_global(|state: &mut DiagnosticsState, _| {
                            if let Some(job) = state.emulation.active.as_mut().filter(|job| job.id == id) {
                                job.snapshot = Some(snapshot.clone());
                            }
                        }).is_err() { return; }
                    }
                    if snapshot.is_terminal() {
                        break match snapshot.status.as_ref() {
                            "completed" => None,
                            "cancelled" if removing => Some(t!("LaunchPrereq.emulation.removeCancelled")),
                            "cancelled" => Some(t!("LaunchPrereq.emulation.cancelled")),
                            _ => Some(snapshot.message.as_deref().map(SharedString::from)
                                .unwrap_or_else(|| t!("LaunchPrereq.emulation.taskUnknown"))),
                        };
                    }
                    Timer::after(Duration::from_millis(150)).await;
                };
                if cx.update_global(|state: &mut DiagnosticsState, _| {
                    state.emulation.active = None;
                    state.emulation.notice = notice;
                    state.emulation.checking = true;
                    state.emulation.check_failed = false;
                }).is_ok() {
                    // The task's terminal result does not prove files remain
                    // valid or that a provider is active. Re-read the cached
                    // local artifact and system configuration after completion.
                    read_rows(cx).await;
                }
            }).detach();
        }
        Err(error) => { toast::error(cx, SharedString::from(error)); }
    }
}

fn removal_safe(rows: &[ComponentStatus], component: Component) -> bool {
    let selected = match component {
        Component::Box64Ec => ConfiguredProvider::Box64Ec,
        Component::WowBox64 => ConfiguredProvider::WowBox64,
    };
    // Use the same conservative guard as the core: an unknown/other
    // selection in either guest slot could refer to a local absolute path.
    [Component::Box64Ec, Component::WowBox64].into_iter().all(|guest| {
        rows.iter().find(|row| row.component == guest).is_some_and(|row|
            !matches!(row.configured, ConfiguredProvider::Other | ConfiguredProvider::Unknown)
                && row.configured != selected
                && !(row.component == component && row.configured_matches_prepared == Some(true)))
    })
}

fn request_remove(component: Component, scope: &'static str, cx: &mut App) {
    if !is_open(scope, cx) { return; }
    cx.update_global(|state: &mut DiagnosticsState, _| {
        let state = &mut state.emulation;
        if !state.checking && state.active.is_none()
            && !state.check_failed && removal_safe(&state.rows, component)
            && state.rows.iter().any(|row|
                row.component == component
                    && !matches!(&row.prepared, PreparedState::Missing)
                    && row.configured_matches_prepared != Some(true))
        {
            state.remove_confirmation = Some((component, scope));
        }
    });
}

fn dismiss_remove(cx: &mut App) {
    cx.update_global(|state: &mut DiagnosticsState, _| state.emulation.remove_confirmation = None);
}

fn confirm_remove(component: Component, scope: &'static str, cx: &mut App) {
    if !is_open(scope, cx) { return; }
    // No task may start from stale/hidden confirmation state. The core also
    // revalidates its private cache path and the system's selected provider.
    let state = &cx.global::<DiagnosticsState>().emulation;
    if state.remove_confirmation == Some((component, scope))
        && !state.checking && state.active.is_none() && !state.check_failed
        && removal_safe(&state.rows, component)
        && state.rows.iter().any(|row| row.component == component
            && !matches!(&row.prepared, PreparedState::Missing)
            && row.configured_matches_prepared != Some(true))
    {
        start(component, true, cx);
    }
}

fn cancel(cx: &mut App) {
    let id = cx.update_global(|state: &mut DiagnosticsState, _| {
        let job = state.emulation.active.as_mut()?;
        if job.cancel_requested { return None; }
        job.cancel_requested = true;
        Some(job.id.clone())
    });
    if let Some(id) = id { task_manager::cancel_task(&id); }
}

fn provider_label(provider: ConfiguredProvider) -> SharedString {
    match provider {
        ConfiguredProvider::WindowsDefault => t!("LaunchPrereq.emulation.providerWindows"),
        ConfiguredProvider::Box64Ec => "Box64EC".into(),
        ConfiguredProvider::WowBox64 => "WOWBox64".into(),
        ConfiguredProvider::Fex => "FEX".into(),
        ConfiguredProvider::Other => t!("LaunchPrereq.emulation.providerOther"),
        ConfiguredProvider::Unknown => t!("LaunchPrereq.emulation.providerUnknown"),
    }
}

fn hint(c: &ThemeColors, text: SharedString) -> Div {
    div().text_size(px(12.)).line_height(px(18.)).text_color(c.text_secondary).child(text)
}

fn open_prepared(cx: &mut App, path: String) {
    cx.spawn(async move |cx| {
        if let Err(error) = crate::utils::open_path::open(path).await {
            let _ = cx.update(|cx| toast::error(cx, SharedString::from(error)));
        }
    }).detach();
}

/// Optional entry, never a dependency or another blocking startup prompt.
pub(crate) fn entry(c: &ThemeColors, scope: &'static str, enabled: bool) -> Div {
    let actions = c.system_actions();
    div().flex().flex_col().gap(px(4.))
        .child(
            button::command(&actions, SharedString::from(format!("{scope}-open")), false)
                .w_full().justify_between().h_auto().min_h(px(44.)).py(px(8.)).px(px(12.))
                .tab_stop(enabled).opacity(if enabled { 1. } else { 0.55 })
                .child(themed_icon(lucide_gpui::icon!(cpu), 17., c.text_secondary))
                .child(v_stack().flex_1().min_w(px(0.)).gap(px(2.))
                    .child(div().text_size(px(13.)).text_color(c.text_primary)
                        .whitespace_normal().child(t!("LaunchPrereq.emulation.manage")))
                    .child(div().text_size(px(11.)).text_color(c.text_secondary)
                        .whitespace_normal().child(t!("LaunchPrereq.emulation.experimentalTitle"))))
                .child(themed_icon(lucide_gpui::icon!(chevron_right), 15., c.text_muted))
                .when(enabled, |button| button.on_click(move |_, _, cx| open(scope, cx))))
}

fn component_status(c: &ThemeColors, state: &State, row: Option<&ComponentStatus>) -> (SharedString, Hsla, SharedString) {
    if state.check_failed {
        return (t!("Diagnostics.center.check_failed"), c.danger, t!("LaunchPrereq.recheck"));
    }
    match row.map(|row| &row.prepared) {
        Some(PreparedState::Missing) => (t!("LaunchPrereq.emulation.notPrepared"), c.text_secondary, t!("LaunchPrereq.emulation.prepare")),
        Some(PreparedState::Verified { version, .. }) => (
            format!("{} · {version}", t!("LaunchPrereq.emulation.verified")).into(), c.stat_green_text,
            t!("LaunchPrereq.emulation.checkUpdate"),
        ),
        Some(PreparedState::Damaged { .. }) => (t!("LaunchPrereq.emulation.damaged"), c.danger, t!("LaunchPrereq.emulation.repair")),
        None => (if state.checking { t!("Diagnostics.center.checking") } else { t!("LaunchPrereq.emulation.notChecked") },
            c.text_secondary, t!("LaunchPrereq.recheck")),
    }
}

fn job_status(job: &Job) -> (SharedString, Option<f32>) {
    let label = if job.cancel_requested { t!("LaunchPrereq.emulation.cancelling") }
        else if job.removing { t!("LaunchPrereq.emulation.removing") }
        else { t!("LaunchPrereq.emulation.preparing") };
    let fraction = job.snapshot.as_ref().and_then(|snapshot| snapshot.percent)
        .filter(|value| value.is_finite()).map(|value| (value / 100.).clamp(0., 1.) as f32);
    (match fraction {
        Some(fraction) => format!("{label} · {:.0}%", fraction * 100.).into(),
        None => label,
    }, fraction)
}

fn component_row(c: &ThemeColors, state: &State, scope: &'static str, component: Component, narrow: bool) -> Div {
    let actions = c.system_actions();
    let row = state.rows.iter().find(|row| row.component == component);
    let (mut status, mut color, label) = component_status(c, state, row);
    let busy = state.checking || state.active.is_some();
    let job = state.active.as_ref().filter(|job| job.component == component);
    let mut fraction = None;
    if let Some(job) = job {
        (status, fraction) = job_status(job);
        color = c.accent_text;
    }
    let label_element = v_stack().flex_1().min_w(px(0.)).gap(px(3.))
        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(component.title()))
        .child(Tooltip::new(status.clone()).attach(
            div().id(SharedString::from(format!("{scope}-{}-status", component.id())))
                .text_size(px(12.)).line_height(px(17.)).text_color(color)
                .line_clamp(2).child(status)));
    let id = SharedString::from(format!("{scope}-{}-prepare", component.id()));
    let can_start = !busy;
    let action = if let Some(job) = job {
        button::secondary_button(&actions, SharedString::from(format!("{scope}-{}-cancel", component.id())), t!("common.cancel"))
            .h(px(32.)).tab_stop(!job.cancel_requested).opacity(if job.cancel_requested { 0.62 } else { 1. })
            .when(!job.cancel_requested, |button| button.on_click(|_, _, cx| cancel(cx)))
    } else {
        let primary = row.is_some_and(|row| matches!(row.prepared, PreparedState::Missing | PreparedState::Damaged { .. }))
            && !state.check_failed;
        let control = if primary { button::tinted_action(&actions, id) } else { button::command(&actions, id, false) };
        control.h(px(32.)).child(label)
            .tab_stop(can_start).opacity(if can_start { 1. } else { 0.55 })
            .when(can_start, |button| button.on_click(move |_, _, cx| {
                if cx.global::<DiagnosticsState>().emulation.check_failed
                    || !cx.global::<DiagnosticsState>().emulation.rows.iter().any(|row| row.component == component)
                { refresh(cx); } else { start(component, false, cx); }
            }))
    };
    let details = Tooltip::new(t!("LaunchPrereq.emulation.details")).attach(
        button::icon_action(&actions, SharedString::from(format!("{scope}-{}-details", component.id())), lucide_gpui::icon!(chevron_right))
            .size(px(32.)).on_click(move |_, _, cx| navigate(scope, ManagerPage::Details(component), cx)));
    let controls = h_stack().gap(px(6.)).items_center().justify_end().flex_wrap().child(action).child(details);
    v_stack().gap(px(6.)).px(px(12.)).py(px(10.)).min_w(px(0.))
        .child(div().flex().gap(px(10.)).when(narrow, |r| r.flex_col())
            .when(!narrow, |r| r.items_center()).child(label_element).child(controls))
        .when_some(fraction, |row, value| row.child(progress::meter(c, value, px(4.))))
}

fn overview(c: &ThemeColors, state: &State, scope: &'static str, narrow: bool) -> Div {
    let actions = c.system_actions();
    let mut body = v_stack().gap(px(10.)).min_w(px(0.))
        .child(hint(c, t!("LaunchPrereq.emulation.cacheOnly")))
        .child(v_stack().border_1().border_color(c.border).rounded(px(12.)).overflow_hidden()
            .child(component_row(c, state, scope, Component::Box64Ec, narrow))
            .child(div().h(px(1.)).mx(px(12.)).bg(c.border))
            .child(component_row(c, state, scope, Component::WowBox64, narrow)));
    if let Some(notice) = &state.notice {
        body = body.child(Tooltip::new(notice.clone()).attach(div()
            .id("arm-emulation-notice").text_size(px(12.)).text_color(c.danger).line_clamp(3).child(notice.clone())));
    }
    body.child(button::ghost_control(&actions, "arm-emulation-guide")
        .justify_start().h(px(30.)).text_color(c.accent_text)
        .child(themed_icon(lucide_gpui::icon!(info), 14., c.accent_text))
        .child(t!("LaunchPrereq.emulation.guide"))
        .on_click(move |_, _, cx| navigate(scope, ManagerPage::Guide, cx)))
}

fn details(c: &ThemeColors, state: &State, scope: &'static str, component: Component) -> Div {
    let actions = c.system_actions();
    let row = state.rows.iter().find(|row| row.component == component).filter(|_| !state.check_failed);
    let (status, color, _) = component_status(c, state, row);
    let mut body = v_stack().gap(px(12.)).min_w(px(0.))
        .child(div().text_size(px(13.)).line_height(px(19.)).text_color(color).child(status));
    let mut controls = h_stack().gap(px(8.)).flex_wrap();
    if let Some(row) = row {
        body = body.child(hint(c, format!("{} · {}", t!("LaunchPrereq.emulation.configuredProvider"),
            provider_label(row.configured)).into()));
        if let Some(matches) = row.configured_matches_prepared {
            body = body.child(hint(c, if matches { t!("LaunchPrereq.emulation.configMatch") } else { t!("LaunchPrereq.emulation.configMismatch") }));
        }
        if let PreparedState::Damaged { detail } = &row.prepared {
            body = body.child(hint(c, detail.clone().into()));
        }
        if let PreparedState::Verified { directory, .. } = &row.prepared {
            let path = directory.to_string_lossy().into_owned();
            controls = controls.child(button::secondary_button(&actions, "arm-emulation-folder", t!("LaunchPrereq.emulation.openFolder"))
                .on_click(move |_, _, cx| open_prepared(cx, path.clone())));
        }
        if !matches!(row.prepared, PreparedState::Missing) {
            if !removal_safe(&state.rows, component) {
                body = body.child(hint(c, t!("LaunchPrereq.emulation.removeSelected")));
            } else if state.active.is_none() && !state.checking {
                controls = controls.child(button::secondary_button(&actions, "arm-emulation-remove", t!("LaunchPrereq.emulation.remove"))
                    .text_color(c.danger).on_click(move |_, _, cx| request_remove(component, scope, cx)));
            }
        }
    }
    if let Some(job) = state.active.as_ref().filter(|job| job.component == component) {
        let (status, fraction) = job_status(job);
        body = body.child(hint(c, status))
            .when_some(fraction, |body, fraction| body.child(progress::meter(c, fraction, px(4.))))
            .when_some(job.snapshot.as_ref().and_then(|s| s.message.as_ref()), |body, message| body.child(hint(c, message.as_ref().into())));
        controls = controls.child(button::secondary_button(&actions, "arm-emulation-detail-cancel", t!("common.cancel"))
            .tab_stop(!job.cancel_requested).opacity(if job.cancel_requested { 0.62 } else { 1. })
            .when(!job.cancel_requested, |button| button.on_click(|_, _, cx| cancel(cx))));
    }
    body.child(hint(c, t!("LaunchPrereq.emulation.cacheOnly"))).child(controls)
}

fn guide(c: &ThemeColors) -> Div {
    let actions = c.system_actions();
    v_stack().gap(px(10.)).child(hint(c, t!("LaunchPrereq.emulation.managedDescription")))
        .child(hint(c, t!("LaunchPrereq.emulation.experimentalDescription")))
        .child(h_stack().flex_wrap().gap(px(8.))
            .child(button::secondary_button(&actions, "arm-emulation-box64-docs", "Box64EC / WOWBox64")
                .on_click(|_, _, cx| crate::ui::overlays::launch_prereq::open_box64_docs(cx)))
            .child(button::secondary_button(&actions, "arm-emulation-fex-docs", "FEX")
                .on_click(|_, _, cx| crate::ui::overlays::launch_prereq::open_fex_docs(cx))))
}

/// A single-layer, bounded dialog. Details/confirmation replace, rather than
/// extend, the current content so the main task never becomes a tower of options.
pub(crate) fn card(c: &ThemeColors, viewport: Size<Pixels>, cx: &App, scope: &'static str) -> Div {
    let state = &cx.global::<DiagnosticsState>().emulation;
    let actions = c.system_actions();
    let width = (viewport.width - px(32.)).max(px(0.)).min(px(500.));
    let inset = px(if viewport.width <= px(760.) { 16. } else { 24. });
    let confirmation = state.remove_confirmation.filter(|(_, source)| *source == scope);
    let (title, body) = if let Some((component, _)) = confirmation {
        (t!("LaunchPrereq.emulation.remove"), v_stack().gap(px(10.))
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(component.title()))
            .child(hint(c, t!("LaunchPrereq.emulation.removeConfirm"))))
    } else {
        match state.page {
            ManagerPage::Overview => (t!("LaunchPrereq.emulation.managerTitle"), overview(c, state, scope, width - inset * 2. < px(380.))),
            ManagerPage::Details(component) => (component.title().into(), details(c, state, scope, component)),
            ManagerPage::Guide => (t!("LaunchPrereq.emulation.guide"), guide(c)),
        }
    };
    let footer = if let Some((component, _)) = confirmation {
        dialog::actions(c,
            button::secondary_button(&actions, "arm-emulation-remove-cancel", t!("common.cancel"))
                .on_click(|_, _, cx| dismiss_remove(cx)),
            button::danger_button(&actions, "arm-emulation-remove-confirm", t!("LaunchPrereq.emulation.remove"))
                .on_click(move |_, _, cx| confirm_remove(component, scope, cx)))
    } else {
        let back_button = button::secondary_button(&actions, "arm-emulation-back", t!("common.back"))
            .on_click(move |_, _, cx| back(scope, cx));
        if state.page == ManagerPage::Overview {
            let busy = state.checking || state.active.is_some();
            dialog::actions(c, back_button,
                button::secondary_button(&actions, "arm-emulation-refresh",
                    if state.checking { t!("Diagnostics.center.checking") } else { t!("LaunchPrereq.emulation.inspect") })
                    .tab_stop(!busy).opacity(if busy { 0.55 } else { 1. })
                    .when(!busy, |button| button.on_click(|_, _, cx| refresh(cx))))
        } else {
            dialog::actions(c, Empty {}, back_button)
        }
    };
    dialog::container(c, width).max_h(viewport.height * 0.9)
        .child(dialog::title_bar(c, title, move |cx| close(scope, cx)))
        .child(div().id("arm-emulation-content").flex_shrink().min_h(px(0.)).px(inset).pb(px(14.))
            .overflow_y_scrollbar().child(body))
        .child(footer.px(inset))
}
