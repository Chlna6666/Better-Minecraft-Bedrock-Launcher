use crate::ui::components::{
    button, dialog, icon::themed_icon, modal, scroll::ScrollableElement as _, tooltip::Tooltip,
};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{
    LauncherConnectivityItem, LauncherConnectivityStatus, SettingsPageState,
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use gpui::*;
use std::rc::Rc;
use std::time::Duration;
use tracing::warn;

#[derive(Clone, Copy)]
struct ConnectivityService {
    name: &'static str,
    url: &'static str,
}

#[derive(Clone, Copy)]
struct ConnectivityGroup {
    services: &'static [ConnectivityService],
}

const CONNECTIVITY_GROUPS: &[ConnectivityGroup] = &[
    ConnectivityGroup {
        services: &[
            ConnectivityService {
                name: "BMCBL API",
                url: "https://api.chlna6666.com/",
            },
            ConnectivityService {
                name: "GitHub API",
                url: "https://api.github.com/",
            },
        ],
    },
    ConnectivityGroup {
        services: &[
            ConnectivityService {
                name: "Xbox Live Auth",
                url: "https://user.auth.xboxlive.com",
            },
            ConnectivityService {
                name: "Xbox XSTS Auth",
                url: "https://xsts.auth.xboxlive.com",
            },
            ConnectivityService {
                name: "GDK Download",
                url: "http://assets1.xboxlive.cn/",
            },
            ConnectivityService {
                name: "UWP Download",
                url: "http://tlu.dl.delivery.mp.microsoft.com/",
            },
            ConnectivityService {
                name: "UWP URL Parse",
                url: "https://fe3.delivery.mp.microsoft.com/",
            },
        ],
    },
    ConnectivityGroup {
        services: &[
            ConnectivityService {
                name: "CurseForge",
                url: "https://www.curseforge.com/minecraft-bedrock/",
            },
            ConnectivityService {
                name: "GitHub",
                url: "https://github.com",
            },
        ],
    },
];

pub(super) fn row(colors: &ThemeColors, _i18n: &I18n, busy: bool) -> impl IntoElement {
    super::launcher_setting(colors, t!("Settings.connection"))
        .child(
            crate::ui::components::button::command(colors, "settings-launcher-connectivity", false)
                .child(t!("SettingsOverview.connectivity_test"))
                .on_click(|event, _, cx| {
                    if event.standard_click() {
                        open_panel(cx);
                    }
                }),
        )
        .when(busy, |row| row.opacity(0.75))
}

pub(in crate::ui::views::settings) fn open_panel(cx: &mut App) {
    let run = cx.update_global(|s: &mut SettingsPageState, _| {
        s.launcher_connectivity_open = true;
        !s.launcher_connectivity_running
    });
    if run {
        spawn_run_connectivity_tests(cx);
    }
}

pub(super) fn render_connectivity_modal(
    colors: &ThemeColors,
    _i18n: &I18n,
    state: &SettingsPageState,
    window_width: Pixels,
    window_height: Pixels,
) -> Option<AnyElement> {
    if !state.launcher_connectivity_open {
        return None;
    }
    let compact = window_width <= px(760.);
    let inset = px(if compact { 16. } else { 24. });
    let actions = colors.system_actions();
    // Keep the same five-row viewport as the reference; the production-only
    // endpoints remain available in the scrolling body without growing the shell.
    let dialog_height = px(if compact { 440. } else { 444. }).min(window_height * 0.90);
    let handle = modal::DismissHandle::new();
    let close = handle.clone();
    let busy = state.launcher_connectivity_running;
    let proxy = button::secondary_button(
        &actions,
        "launcher-connectivity-proxy",
        t!("Connectivity.proxy"),
    )
    .h(px(34.))
    .on_click(|event, _, cx| {
        if event.standard_click() {
            release_launcher_connectivity_state(cx);
            super::open_panel(super::LauncherPanel::Downloads, cx);
        }
    });
    let retest = button::command(&actions, "launcher-connectivity-refresh", true)
        .h(px(34.))
        .tab_stop(!busy)
        .opacity(if busy { 0.62 } else { 1. })
        .child(themed_icon(
            lucide_gpui::icon!(refresh_cw),
            15.,
            actions.btn_primary_text,
        ))
        .child(t!("DownloadPage.cdn_retest"))
        .when(!busy, |button| {
            button.on_click(|event, _, cx| {
                if event.standard_click() {
                    spawn_run_connectivity_tests(cx);
                }
            })
        });
    let body = div()
        .id("launcher-connectivity-list-scroll")
        .min_h(px(0.))
        .flex_shrink()
        .px(inset)
        .pt(px(6.))
        .pb(px(18.))
        .overflow_y_scrollbar()
        .child(
            v_stack()
                .gap(px(17.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(colors.text_secondary)
                        .child(t!("LauncherSettings.connectivity_test_desc")),
                )
                .child(render_connectivity_list(colors, state)),
        );
    let card = dialog::container(colors, px(472.))
        .max_w((window_width - px(32.)).max(px(0.)).min(px(472.)))
        .max_h(dialog_height)
        .child(
            dialog::title_bar(colors, t!("Connectivity.title"), move |cx| {
                close.dismiss(cx)
            })
            .h(px(if compact { 60. } else { 58. })),
        )
        .child(body)
        .child(
            dialog::actions(colors, proxy, retest)
                .px(inset)
                .py(px(if compact { 12. } else { 15. }))
                .min_h(px(if compact { 59. } else { 65. })),
        );
    Some(modal::dismissible_layer(
        card,
        colors.backdrop,
        Rc::new(release_launcher_connectivity_state),
        modal::DismissOptions::default().with_handle(handle),
    ))
}

fn initial_items() -> Vec<LauncherConnectivityItem> {
    let mut items = Vec::new();
    for (group_index, group) in CONNECTIVITY_GROUPS.iter().enumerate() {
        for (item_index, service) in group.services.iter().enumerate() {
            items.push(LauncherConnectivityItem {
                group_index,
                item_index,
                name: SharedString::from(service.name),
                url: SharedString::from(service.url),
                status: LauncherConnectivityStatus::Pending,
                latency_ms: None,
                error: None,
            });
        }
    }
    items
}

fn spawn_run_connectivity_tests(cx: &mut App) {
    let req_id = match cx.update_global(|settings: &mut SettingsPageState, _cx| -> Option<u64> {
        if settings.launcher_connectivity_running || settings.launcher_connectivity_task.is_some() {
            return None;
        }
        settings.launcher_connectivity_req_id =
            settings.launcher_connectivity_req_id.saturating_add(1);
        settings.launcher_connectivity_running = true;
        settings.launcher_connectivity_items = initial_items();
        Some(settings.launcher_connectivity_req_id)
    }) {
        Some(req_id) => req_id,
        None => return,
    };

    let mut test_probes: Vec<(usize, usize, String)> = Vec::new();
    for (group_index, group) in CONNECTIVITY_GROUPS.iter().enumerate() {
        for (item_index, service) in group.services.iter().enumerate() {
            test_probes.push((group_index, item_index, service.url.to_string()));
        }
    }

    let clear_task = |cx: &mut AsyncApp| {
        if let Err(err) = cx.update_global(|_settings: &mut SettingsPageState, _cx| {}) {
            warn!("connectivity clear task failed: {err:?}");
        }
    };

    let task = cx.spawn(async move |cx| {
        if let Err(err) = cx.update_global(|settings: &mut SettingsPageState, _cx| {
            if settings.launcher_connectivity_req_id != req_id {
                return;
            }
            for item in &mut settings.launcher_connectivity_items {
                item.status = LauncherConnectivityStatus::Loading;
                item.latency_ms = None;
                item.error = None;
            }
        }) {
            warn!("connectivity set loading failed: {err:?}");
            clear_task(cx);
            return;
        }

        let mut probe_results = FuturesUnordered::new();
        for (group_index, item_index, url) in test_probes {
            probe_results.push(cx.background_spawn(async move {
                let result = crate::utils::network::measure_response_latency(url);
                (group_index, item_index, Some(result))
            }));
        }

        while let Some((group_index, item_index, result)) = probe_results.next().await {
            let Some(result) = result else {
                break;
            };
            if let Err(err) = cx.update_global(|settings: &mut SettingsPageState, _cx| {
                if settings.launcher_connectivity_req_id != req_id {
                    return;
                }
                if let Some(item) = settings
                    .launcher_connectivity_items
                    .iter_mut()
                    .find(|it| it.group_index == group_index && it.item_index == item_index)
                {
                    match result {
                        Ok(latency) => {
                            item.status = LauncherConnectivityStatus::Success;
                            item.latency_ms = Some(latency);
                            item.error = None;
                        }
                        Err(error) => {
                            item.status = LauncherConnectivityStatus::Error;
                            item.latency_ms = None;
                            item.error = Some(SharedString::from(error));
                        }
                    }
                }
            }) {
                warn!("connectivity set result failed: {err:?}");
                clear_task(cx);
                return;
            }
        }

        if let Err(err) = cx.update_global(|settings: &mut SettingsPageState, _cx| {
            if settings.launcher_connectivity_req_id != req_id {
                return;
            }
            settings.launcher_connectivity_running = false;
        }) {
            warn!("connectivity finalize failed: {err:?}");
        }

        clear_task(cx);
    });
    task.detach();

    cx.update_global(|settings: &mut SettingsPageState, _cx| {
        settings.launcher_connectivity_task = None;
    });
}

fn release_launcher_connectivity_state(cx: &mut App) {
    cx.update_global(|settings: &mut SettingsPageState, _cx| {
        settings.release_launcher_connectivity_state();
    });
}

fn render_connectivity_list(colors: &ThemeColors, state: &SettingsPageState) -> Div {
    let mut list = v_stack().w_full().min_w(px(0.));
    for (group_index, group) in CONNECTIVITY_GROUPS.iter().enumerate() {
        for (item_index, service) in group.services.iter().enumerate() {
            let item = state
                .launcher_connectivity_items
                .iter()
                .find(|item| item.group_index == group_index && item.item_index == item_index);
            list = list.child(item_row(
                colors,
                service,
                item,
                group_index * 100 + item_index,
            ));
        }
    }
    list
}

fn item_row(
    colors: &ThemeColors,
    service: &ConnectivityService,
    item: Option<&LauncherConnectivityItem>,
    index: usize,
) -> Stateful<Div> {
    let (label, color) = match item.map(|item| item.status) {
        Some(LauncherConnectivityStatus::Loading) => {
            (t!("Connectivity.stats.running"), colors.text_secondary)
        }
        Some(LauncherConnectivityStatus::Success) => {
            let latency = item.and_then(|item| item.latency_ms).unwrap_or(0);
            let color = if latency < 200 {
                colors.stat_green_text
            } else if latency < 600 {
                colors.stat_orange_text
            } else {
                colors.danger
            };
            (SharedString::from(format!("{latency} ms")), color)
        }
        Some(LauncherConnectivityStatus::Error) => (t!("Connectivity.status.error"), colors.danger),
        _ => (t!("Connectivity.stats.pending"), colors.text_secondary),
    };
    let loading = item.is_some_and(|item| item.status == LauncherConnectivityStatus::Loading);
    let tooltip = item.and_then(|item| item.error.as_deref()).map_or_else(
        || service.url.to_owned(),
        |message| crate::utils::log_privacy::redact_log_text(message).into_owned(),
    );
    Tooltip::new(tooltip).attach(
        h_stack()
            .id(("launcher-connectivity-row", index))
            .w_full()
            .min_w(px(0.))
            .min_h(px(52.))
            .px(px(12.))
            .py(px(10.))
            .border_b_1()
            .border_color(colors.border)
            .items_center()
            .justify_between()
            .gap(px(12.))
            .text_size(px(13.))
            .child(div().min_w(px(0.)).truncate().child(service.name))
            .child(
                h_stack()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .text_color(color)
                    .when(loading, |state| state.child(loading_badge(colors)))
                    .child(label),
            ),
    )
}

fn loading_badge(colors: &ThemeColors) -> AnyElement {
    div()
        .relative()
        .w(px(48.))
        .h(px(14.))
        .rounded(px(crate::ui::theme::tokens::radius::FULL))
        .bg(Hsla {
            a: 0.09,
            ..colors.accent
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(3.))
                .child(
                    div()
                        .w(px(3.5))
                        .h(px(3.5))
                        .rounded(px(crate::ui::theme::tokens::radius::FULL))
                        .bg(Hsla {
                            a: 0.85,
                            ..colors.accent
                        })
                        .with_visual_animation(
                            "launcher-connectivity-loading-dot-1",
                            loading_dot_motion(Duration::from_millis(720)),
                        )
                        .expect("animation declares presentation properties"),
                )
                .child(
                    div()
                        .w(px(4.))
                        .h(px(4.))
                        .rounded(px(crate::ui::theme::tokens::radius::FULL))
                        .bg(Hsla {
                            a: 0.85,
                            ..colors.accent
                        })
                        .with_visual_animation(
                            "launcher-connectivity-loading-dot-2",
                            loading_dot_motion(Duration::from_millis(900)),
                        )
                        .expect("animation declares presentation properties"),
                )
                .child(
                    div()
                        .w(px(3.5))
                        .h(px(3.5))
                        .rounded(px(crate::ui::theme::tokens::radius::FULL))
                        .bg(Hsla {
                            a: 0.85,
                            ..colors.accent
                        })
                        .with_visual_animation(
                            "launcher-connectivity-loading-dot-3",
                            loading_dot_motion(Duration::from_millis(1080)),
                        )
                        .expect("animation declares presentation properties"),
                ),
        )
        .into_any_element()
}

fn loading_dot_motion(duration: Duration) -> Animation {
    Animation::from_spec(
        AnimationSpec::new(duration / 2)
            .repeat(RepeatMode::Forever)
            .direction(AnimationDirection::Alternate),
    )
    .with_property(AnimationProperty::opacity(0.28, 1.0))
}
