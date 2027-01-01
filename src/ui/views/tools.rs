use crate::ui::components::{
    button::{ghost_control, icon_action, selectable},
    icon::themed_icon,
    page_shell::{page_frame, page_title},
    scroll::ScrollableElement as _,
};
use crate::ui::navigation::{self, AppRoute, RouteTarget};
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use gpui::*;

mod console;
#[cfg(all(target_os = "windows", target_arch = "aarch64"))]
pub(crate) mod emulation;
pub(crate) use console::{close_console, render_console};

#[derive(IntoElement)]
pub(crate) struct ToolsPage;

pub(crate) fn open_diagnostics(cx: &mut App, from_settings: bool) {
    use crate::ui::state::diagnostics::DiagnosticsState;
    cx.update_global(|state: &mut DiagnosticsState, _| state.tools_origin_settings = from_settings);
    navigation::navigate_target(cx, RouteTarget::Diagnostics);

}

fn back_from_diagnostics(cx: &mut App) {
    use crate::ui::state::diagnostics::DiagnosticsState;
    if cx.global::<DiagnosticsState>().tools_origin_settings {
        navigation::set_route(cx, AppRoute::Settings);
    } else {
        navigation::navigate_target(cx, RouteTarget::Tools);
    }
}

fn catalog(window: &mut Window, cx: &mut App) {
    use crate::ui::views::download::{self, state::DownloadTab};
    navigation::set_route(cx, AppRoute::Download);
    download::select_tab(DownloadTab::Plugin, window, cx);
}

fn tool_row(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    glyph: &'static str,
    label: SharedString,
    description: SharedString,
) -> Stateful<Div> {
    selectable(c, id)
        .w_full()
        .min_h(px(72.))
        .flex_none()
        .px(px(6.))
        .py(px(14.))
        .rounded(px(0.))
        .flex()
        .items_center()
        .gap(px(12.))
        .border_b_1()
        .border_color(c.border)
        .child(
            h_stack()
                .size(px(32.))
                .flex_none()
                .items_center()
                .justify_center()
                .child(themed_icon(glyph, 22., c.text_secondary)),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(15.))
                        .line_height(px(19.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.text_primary)
                        .child(label),
                )
                .when(!description.is_empty(), |label| {
                    label.child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(c.text_secondary)
                            .child(description),
                    )
                }),
        )
        .child(themed_icon(
            lucide_gpui::icon!(chevron_right),
            15.,
            c.text_secondary,
        ))
}

impl RenderOnce for ToolsPage {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let size = window.viewport_size();
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let section = |title: SharedString| {
            div()
                .min_h(px(36.))
                .flex()
                .items_center()
                .text_size(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title)
        };
        let mut tools = v_stack().w_full();
        let mut has_tools = false;
        for page in crate::plugins::runtime::tool_pages(cx) {
            let Some(link) = page.navigation else {
                continue;
            };
            has_tools = true;
            let glyph = link.icon.as_deref().and_then(crate::ui::views::plugin::elements::registered_icon_path).unwrap_or(lucide_gpui::icon!(puzzle));
            let route = RouteTarget::Tool {
                plugin_id: page.plugin_id,
                page_id: page.page_id,
            };
            let id = SharedString::from(route.pathname().into_owned());
            let name: SharedString = link.label.into();
            let description = if name.trim() == page.title.trim() {
                SharedString::default()
            } else {
                page.title
            };
            tools = tools.child(
                tool_row(
                    &c,
                    id,
                    glyph,
                    name,
                    description,
                )
                .on_click(move |event, _, cx| { if event.standard_click() { navigation::navigate_target(cx, route.clone()); } }),
            );
        }
        let discover = diag_link(&c, "tools-plugin-catalog", t!("PluginSettings.explore"))
            .on_click(|event, window, cx| {
                if event.standard_click() {
                    catalog(window, cx);
                }
            });
        let maintenance = v_stack()
            .child(section(t!("TopNav.tools_maintenance")))
            .child(
                tool_row(
                    &c,
                    "tools-diagnostics",
                    lucide_gpui::icon!(activity),
                    t!("Diagnostics.center.title"),
                    t!("Diagnostics.center.tools_description"),
                )
                .relative()
                .child(crate::ui::onboarding::targets::observe(
                    crate::ui::onboarding::targets::Target::ToolboxDiagnostics,
                ))
                .on_click(|_, _, cx| open_diagnostics(cx, false)),
            )
            .when(cfg!(target_os = "windows"), |group| {
                #[cfg(target_os = "windows")]
                let group = group
                    .child(
                        tool_row(
                            &c,
                            "tools-uwp-backup",
                            lucide_gpui::icon!(archive),
                            t!("UwpBackup.export_backup"),
                            t!("Diagnostics.center.uwp_description"),
                        )
                        .on_click(|_, _, cx| {
                            crate::ui::onboarding::uwp_safety::request_manual_release_backup(cx)
                        }),
                    )
                    .child(
                        tool_row(
                            &c,
                            "tools-data-migration",
                            lucide_gpui::icon!(hard_drive),
                            t!("StorageMigration.manual_title"),
                            t!("StorageMigration.manual_description"),
                        )
                        .on_click(|_, _, cx| {
                            crate::ui::overlays::storage_migration::open_manual(cx)
                        }),
                    );
                group
            })
            .child(
                tool_row(
                    &c,
                    "tools-console",
                    lucide_gpui::icon!(terminal),
                    t!("TopNav.tools_console"),
                    t!("Diagnostics.center.console_description"),
                )
                .on_click(|_, _, cx| console::open_console(cx)),
            );

        let content = v_stack().w_full().max_w(px(880.)).pb(px(20.))
            .child(tool_row(
                &c, "tools-map-studio", lucide_gpui::icon!(map),
                t!("MapStudio.title"), t!("MapStudio.blurb"),
            ).on_click(|event, window, cx| {
                if event.standard_click() {
                    crate::ui::window::map_viewer::open(None, window, cx);
                }
            })).child(div().h(px(18.)).flex_none());
        let content = if has_tools {
            content
                .child(
                    h_stack()
                        .items_center()
                        .justify_between()
                        .child(section(t!("TopNav.tools_plugins")))
                        .child(discover),
                )
                .child(tools)
                .child(div().pt(px(24.)).child(maintenance))
        } else {
            content.child(maintenance).child(
                h_stack()
                    .pt(px(12.))
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(8.))
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(t!("TopNav.tools_no_plugins"))
                    .child(discover),
            )
        };

        page_frame(
            v_stack()
                .size_full()
                .px(crate::ui::components::tabs::section_content_inset(
                    size.width,
                ))
                .pt(px(19.))
                .gap(px(12.))
                .text_color(c.text_primary)
                .child(page_title(t!("TopNav.toolbox")))
                .child(
                    div()
                        .id("tools-list")
                        .min_h(px(0.))
                        .flex_1()
                        .overflow_y_scrollbar()
                        .child(h_stack().w_full().justify_center().child(content)),
                ),
        )
    }
}

#[derive(IntoElement)]
pub(crate) struct DiagnosticsPage;

fn diag_link(c: &ThemeColors, id: &'static str, label: SharedString) -> Stateful<Div> {
    ghost_control(c, id)
        .min_h(px(34.))
        .px(px(5.))
        .gap(px(4.))
        .text_size(px(13.))
        .text_color(c.accent_text)
        .child(label)
        .child(themed_icon(
            lucide_gpui::icon!(chevron_right),
            13.,
            c.accent_text,
        ))
}

fn diag_group(c: &ThemeColors, title: SharedString, body: impl IntoElement) -> Div {
    v_stack()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(16.))
                .line_height(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .w_full()
                .overflow_hidden()
                .border_1()
                .border_color(c.border)
                .bg(c.paper)
                .rounded(px(16.))
                .child(body),
        )
}

fn diag_line(
    c: &ThemeColors,
    label: SharedString,
    description: Option<SharedString>,
    badge: Option<(&'static str, Hsla)>,
    action: impl IntoElement,
    separator: bool,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(if badge.is_some() { 76. } else { 62. }))
        .px(px(19.))
        .py(px(10.))
        .items_center()
        .gap(px(15.))
        .when(separator, |row| row.border_t_1().border_color(c.border))
        .when_some(badge, |row, (glyph, color)| {
            row.child(
                h_stack()
                    .size(px(46.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(14.))
                    .bg(color.opacity(0.12))
                    .child(themed_icon(glyph, 21., color)),
            )
        })
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .font_weight(if badge.is_some() {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .child(label),
                )
                .when_some(description, |info, description| {
                    info.child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(c.text_secondary)
                            .child(description),
                    )
                }),
        )
        .child(action)
}

#[cfg(target_os = "windows")]
fn preflight_line(c: &ThemeColors, cx: &mut App) -> Div {
    use crate::ui::state::diagnostics::PreflightInspection;
    use crate::ui::views::manage::state::ManagePageState;
    let current = cx.global::<ManagePageState>().selected().map(|entry| PreflightInspection {
        name: entry.name.clone(), path: entry.path.clone(), kind: entry.kind.clone(), result: None,
    });
    let label = current.is_none().then(|| t!("Diagnostics.center.no_instance"));
    let action = diag_link(c, "diagnostics-prerequisites", t!("Diagnostics.center.check"))
        .opacity(if current.is_some() { 1. } else { 0.5 })
        .tab_stop(current.is_some())
        .when_some(current, |action, target| {
            action.on_click(move |event, _, cx| {
                if event.standard_click() {
                    start_diagnostics_preflight(target.name.clone(), target.path.clone(), target.kind.clone(), cx);
                }
            })
        });
    diag_line(c, t!("Diagnostics.center.prerequisites"), label, None, action, true)
}

#[cfg(target_os = "windows")]
fn start_diagnostics_preflight(name: SharedString, path: SharedString, kind: SharedString, cx: &mut App) {
    use crate::ui::state::diagnostics::{DiagnosticsState, PreflightInspection};
    #[cfg(target_arch = "aarch64")]
    {
        emulation::close(emulation::INSTANCE_SCOPE, cx);
        emulation::close(emulation::HOST_SCOPE, cx);
    }
    let generation = cx.update_global(|state: &mut DiagnosticsState, _| {
        state.tools_preflight_generation = state.tools_preflight_generation.wrapping_add(1);
        state.tools_preflight = Some(PreflightInspection {
            name, path: path.clone(), kind: kind.clone(), result: None,
        });
        state.tools_preflight_generation
    });
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            crate::core::minecraft::launcher::preflight::inspect_prerequisites(&kind, &path)
        }).await;
        let result = match result {
            Ok(Ok(check)) => Ok(check),
            Ok(Err(error)) => {
                tracing::warn!(%error, "Could not inspect startup prerequisites");
                Err(())
            }
            Err(error) => {
                tracing::warn!(%error, "Startup prerequisite inspection task failed");
                Err(())
            }
        };
        let _ = cx.update_global(|state: &mut DiagnosticsState, _| {
            if state.tools_preflight_generation == generation
                && let Some(inspection) = state.tools_preflight.as_mut()
            {
                inspection.result = Some(result);
            }
        });
    }).detach();
}

#[cfg(target_os = "windows")]
pub(crate) fn render_diagnostics_preflight(c: &ThemeColors, viewport: Size<Pixels>, cx: &App) -> Option<AnyElement> {
    use crate::core::minecraft::launcher::preflight::{LaunchPlatform, detect_platform};
    use crate::ui::components::{button, dialog, modal};
    use crate::ui::state::diagnostics::DiagnosticsState;
    #[cfg(target_arch = "aarch64")]
    if let Some(scope) = [emulation::INSTANCE_SCOPE, emulation::HOST_SCOPE]
        .into_iter().find(|scope| emulation::is_open(scope, cx))
    {
        return Some(modal::dismissible_layer(
            emulation::card(c, viewport, cx, scope), c.backdrop,
            std::rc::Rc::new(move |cx| emulation::close(scope, cx)), modal::DismissOptions::default(),
        ));
    }
    let inspection = cx.global::<DiagnosticsState>().tools_preflight.as_ref()?;
    let platform = detect_platform(&inspection.kind);
    #[cfg(target_arch = "aarch64")]
    let row_height = px(38.);
    #[cfg(not(target_arch = "aarch64"))]
    let row_height = px(52.);
    let row = |label: SharedString, good: Option<bool>| {
        let (status, color) = match good {
            Some(true) => (t!("Diagnostics.center.preflight_ok"), c.stat_green_text),
            Some(false) => (t!("Diagnostics.center.preflight_issue"), c.danger),
            None => (t!("Diagnostics.center.checking"), c.text_secondary),
        };
        h_stack().w_full().min_h(row_height).gap(px(10.)).px(px(12.))
            .items_center().justify_between().border_b_1().border_color(c.border)
            .text_size(px(13.))
            .child(div().flex_1().min_w(px(0.)).truncate().child(label))
            .child(div().flex_none().text_color(color).child(status))
    };
    let static_row = |label: SharedString, good: bool| row(label, Some(good));
    let gaming_services = |name: &str| name == "Microsoft.GamingServices";
    let visual_cpp = |name: &str| name.starts_with("Microsoft.VCLibs.");
    let mut rows = v_stack().w_full().min_w(px(0.));
    match inspection.result.as_ref() {
        None => {
            rows = rows.child(row("Gaming Services".into(), None))
                .child(row(t!("Diagnostics.center.preflight_visual_cpp"), None))
                .child(row(t!("Diagnostics.center.preflight_store"), None));
            match platform {
                LaunchPlatform::Uwp => rows = rows.child(row(t!("Diagnostics.center.preflight_developer"), None)),
                LaunchPlatform::Gdk => rows = rows.child(row("GameInput".into(), None))
                    .child(row("Windows App SDK".into(), None)),
            }
        }
        Some(Err(())) => rows = rows.child(div().py(px(12.)).text_size(px(13.)).text_color(c.danger)
            .child(t!("Diagnostics.center.check_failed"))),
        Some(Ok(check)) => {
            use crate::ui::overlays::launch_prereq as architecture_ui;
            #[cfg(not(target_arch = "aarch64"))]
            if architecture_ui::architecture_visible(&check.architecture) {
                rows = rows.child(v_stack().w_full().gap(px(8.)).py(px(10.))
                    .child(div().text_size(px(13.)).child(t!("LaunchPrereq.architecture.title")))
                    .child(div().text_size(px(12.)).text_color(c.text_secondary)
                        .child(architecture_ui::architecture_description(&check.architecture))));
            }
            #[cfg(target_arch = "aarch64")]
            if architecture_ui::architecture_visible(&check.architecture) {
                rows = rows.child(architecture_ui::architecture_section(c, &check.architecture, emulation::INSTANCE_SCOPE, true).pb(px(8.)));
            }
            #[cfg(target_arch = "aarch64")]
            if architecture_ui::third_party_emulation_visible(&check.architecture) {
                rows = rows.child(emulation::entry(c, emulation::INSTANCE_SCOPE, true).pb(px(8.)));
            }
            let issues = &check.missing_uwp_dependencies;
            let missing = |group: &dyn Fn(&str) -> bool| issues.iter().any(|dep| group(&dep.name));
            rows = rows.child(static_row("Gaming Services".into(), !missing(&gaming_services)))
                .child(static_row(t!("Diagnostics.center.preflight_visual_cpp"), !missing(&visual_cpp)))
                .child(static_row(t!("Diagnostics.center.preflight_store"),
                    !missing(&|name| !gaming_services(name) && !visual_cpp(name))));
            match check.platform {
                LaunchPlatform::Uwp => rows = rows.child(static_row(t!("Diagnostics.center.preflight_developer"), !check.developer_mode_required)),
                LaunchPlatform::Gdk => {
                    if architecture_ui::manual_game_input(check) {
                        #[cfg(target_arch = "aarch64")]
                        {
                            use crate::ui::components::tooltip::Tooltip;
                            // The detailed warning remains available on the actual launch
                            // prerequisite screen and here on the help control.
                            rows = rows.child(h_stack().min_h(row_height).gap(px(8.)).px(px(12.)).py(px(4.))
                                .items_center().justify_between().flex_wrap().border_b_1().border_color(c.border)
                                .child(div().flex_1().min_w(px(0.)).text_size(px(12.)).text_color(c.stat_orange_text)
                                    .child(t!("LaunchPrereq.issueGameInput.manualTitle")))
                                .child(Tooltip::new(t!("LaunchPrereq.issueGameInput.manualDescription")).attach(
                                    button::secondary_button(&c.system_actions(), "diagnostics-gameinput-docs",
                                        t!("LaunchPrereq.emulation.documentation")).h(px(32.))
                                        .on_click(|_, _, cx| architecture_ui::open_game_input_docs(cx)))));
                        }
                        #[cfg(not(target_arch = "aarch64"))]
                        {
                        rows = rows.child(v_stack().gap(px(8.)).py(px(10.))
                            .child(div().text_size(px(13.)).child(t!("LaunchPrereq.issueGameInput.manualTitle")))
                            .child(div().text_size(px(12.)).text_color(c.text_secondary)
                                .child(t!("LaunchPrereq.issueGameInput.manualDescription")))
                            .child(button::secondary_button(&c.system_actions(), "diagnostics-gameinput-docs",
                                t!("LaunchPrereq.emulation.documentation"))
                                .on_click(|_, _, cx| architecture_ui::open_game_input_docs(cx))));
                        }
                    } else {
                        rows = rows.child(static_row("GameInput".into(), check.game_input_plan.is_none()));
                    }
                    if crate::utils::mc_dependency::windows_app_sdk::supports_runtime(check.architecture.package) {
                        rows = rows.child(static_row("Windows App SDK".into(), check.windows_app_sdk_plan.is_none()));
                    } else {
                        #[cfg(target_arch = "aarch64")]
                        {
                            rows = rows.child(h_stack().w_full().min_h(row_height).gap(px(10.)).px(px(12.))
                                .items_center().justify_between().border_b_1().border_color(c.border)
                                .text_size(px(13.)).child("Windows App SDK")
                                .child(div().text_color(c.text_secondary).child(t!("LaunchPrereq.architecture.unknown"))));
                        }
                        #[cfg(not(target_arch = "aarch64"))]
                        {
                            rows = rows.child(v_stack().gap(px(8.)).py(px(10.))
                                .child(div().text_size(px(13.)).child("Windows App SDK"))
                                .child(div().text_size(px(12.)).text_color(c.text_secondary)
                                    .child(t!("LaunchPrereq.architecture.unknown"))));
                        }
                    }
                },
            }
            if !issues.is_empty() {
                rows = rows.child(crate::ui::overlays::launch_prereq::dependency_list(c, check, true).pt(px(12.)));
            }
        }
    };
    let handle = modal::DismissHandle::new();
    let close = handle.clone();
    let later = handle.clone();
    let actions = c.system_actions();
    let name = inspection.name.clone();
    let path = inspection.path.clone();
    let kind = inspection.kind.clone();
    let busy = inspection.result.is_none();
    let width = (viewport.width - px(32.)).max(px(0.)).min(px(472.));
    let inset = px(if viewport.width <= px(760.) { 16. } else { 24. });
    let card = dialog::container(c, width).max_h(viewport.height * 0.90)
        .child(dialog::title_bar(c, t!("Diagnostics.center.preflight_title"), move |cx| close.dismiss(cx)))
        .child(div().id("diagnostics-preflight-scroll").flex_shrink().min_h(px(0.)).px(inset).pt(px(6.)).pb(px(18.))
            .overflow_y_scrollbar().child(v_stack().gap(px(14.))
                .child(div().text_size(px(13.)).text_color(c.text_secondary)
                    .child(format!("{} · {}", inspection.name, match platform { LaunchPlatform::Uwp => "UWP", LaunchPlatform::Gdk => "GDK" })))
                .child(rows)))
        .child(dialog::actions(c,
            button::secondary_button(&actions, "diagnostics-preflight-close", t!("common.close"))
                .h(px(34.)).on_click(move |_, _, cx| later.dismiss(cx)),
            button::primary_button(&actions, "diagnostics-preflight-retry", t!("LaunchPrereq.recheck"))
                .h(px(34.)).tab_stop(!busy).opacity(if busy { 0.62 } else { 1. })
                .when(!busy, |button| button.on_click(move |_, _, cx| {
                    start_diagnostics_preflight(name.clone(), path.clone(), kind.clone(), cx);
                })),
        ).px(inset));
    Some(modal::dismissible_layer(card, c.backdrop, std::rc::Rc::new(|cx| {
        cx.update_global(|state: &mut DiagnosticsState, _| state.tools_preflight = None);
    }), modal::DismissOptions::default().with_handle(handle)))
}

impl RenderOnce for DiagnosticsPage {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use crate::ui::state::diagnostics::DiagnosticsState;
        use crate::ui::views::settings;
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let app_build: SharedString =
            format!("BMCBL · {}", crate::utils::app_info::version()).into();
        // Read only this window's presentation rate during a real page render.
        // The timestamp identifies a passive sample, not a live counter that wakes idle windows.
        use gpui::diagnostics::performance_metrics as metrics;
        let renderer = match metrics::renderer_backend() {
            RendererBackend::NovaDx11 => Some("DirectX 11"),
            RendererBackend::NovaDx12 => Some("DirectX 12"),
            RendererBackend::NovaOpenGl => Some("OpenGL"),
            RendererBackend::NovaVulkan => Some("Vulkan"),
            RendererBackend::NovaMetal => Some("Metal"),
            _ => None,
        };
        let runtime = renderer.map(|renderer| {
            if let Some(fps) = metrics::window::recent_present_fps(window.window_handle().window_id())
            {
                let time = chrono::Local::now().format("%H:%M:%S").to_string();
                let sample = t!("Diagnostics.center.fps_sample", fps = &fps.to_string(), time = &time);
                format!("{renderer} · {sample}").into()
            } else {
                SharedString::from(renderer)
            }
        });
        let status = v_stack()
            .child(diag_line(
                &c,
                app_build,
                runtime,
                Some((lucide_gpui::icon!(activity), c.accent_text)),
                diag_link(&c, "diagnostics-console", t!("TopNav.tools_console"))
                    .on_click(|_, _, cx| console::open_console(cx)),
                false,
            ))
            .child(diag_line(
                &c,
                t!("Diagnostics.center.network"),
                None,
                None,
                diag_link(&c, "diagnostics-network", t!("Diagnostics.center.test"))
                    .on_click(|_, _, cx| settings::open_diagnostics_network(cx)),
                true,
            ));
        #[cfg(target_os = "windows")]
        let status = status.child(preflight_line(&c, cx));
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        let status = status.when(emulation::supported(), |group| {
            group.child(emulation::entry(&c, emulation::HOST_SCOPE, true).px(px(12.)).py(px(10.)))
        });
        let reports = v_stack()
            .child(diag_line(
                &c,
                t!("Diagnostics.center.game_reports"),
                Some("Minecraft".into()),
                Some((lucide_gpui::icon!(triangle_alert), c.stat_orange_text)),
                diag_link(&c, "diagnostics-game-reports", t!("SettingsOverview.view"))
                    .on_click(|_, _, cx| settings::open_diagnostics_game_history(cx)),
                false,
            ))
            .child(diag_line(
                &c,
                t!("Diagnostics.center.app_reports"),
                None,
                Some((lucide_gpui::icon!(bug), c.accent_text)),
                diag_link(&c, "diagnostics-app-reports", t!("SettingsOverview.view")).on_click(
                    |_, _, cx| {
                        let opened = cx.update_global(|state: &mut DiagnosticsState, _| {
                            state.show_latest_operation_report()
                        });
                        if !opened {
                            crate::ui::components::toast::push(
                                cx,
                                t!("Diagnostics.toast.no_recent_errors"),
                            );
                        }
                    },
                ),
                true,
            ))
            .child(diag_line(
                &c,
                t!("Diagnostics.center.history"),
                None,
                None,
                diag_link(&c, "diagnostics-logs", t!("SettingsOverview.configure"))
                    .on_click(|_, _, cx| settings::open_diagnostics_logs(cx)),
                true,
            ));

        page_frame(
            v_stack()
                .size_full()
                .text_color(c.text_primary)
                .px(px(16.))
                .pt(px(18.))
                .gap(px(20.))
                .child(
                    h_stack()
                        .flex_none()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            icon_action(&c, "diagnostics-back", lucide_gpui::icon!(chevron_left))
                                .rounded_full()
                                .size(px(36.))
                                .on_click(|_, _, cx| back_from_diagnostics(cx)),
                        )
                        .child(page_title(t!("Diagnostics.center.title"))),
                )
                .child(
                    div()
                        .id("diagnostics-page-scroll")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scrollbar()
                        .child(
                            h_stack().w_full().justify_center().child(
                                v_stack()
                                    .w_full()
                                    .max_w(px(880.))
                                    .gap(px(24.))
                                    .pb(px(20.))
                                    .child(diag_group(&c, t!("Diagnostics.center.status"), status))
                                    .child(diag_group(
                                        &c,
                                        t!("Diagnostics.center.reports"),
                                        reports,
                                    )),
                            ),
                        ),
                ),
        )
    }
}
