use super::*;
use crate::ui::components::{
    button::command,
    dialog,
    icon::themed_icon,
    scroll::ScrollableElement as _,
    tabs::{TabItem, Tabs},
};

mod about_examples;
mod catalog;
mod first_use;
mod fixtures;
mod install_samples;
mod launch_fixture;
mod mod_install_sample;

use crate::ui::views::download::curseforge::PreviewProject;
use catalog::{GROUPS, SCENARIOS, Scenario};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Dialog {
    scene: usize,
    dark: bool,
}

/// Full-page previews use their own state. They never make the page-overlay
/// view visible, and hold only example data plus navigation state.
#[derive(Clone)]
pub(super) struct PreviewPage {
    choice: Dialog,
    step: usize,
    focus: FocusHandle,
    return_focus: FocusHandle,
    gallery_scroll: ScrollHandle,
    return_offset: Point<Pixels>,
    credits_from_about: bool,
}

fn fixture_page_scene(scene: usize) -> bool {
    matches!(scene, 11..=15 | 17 | 29 | 31..=35 | 45..=46)
}

#[derive(Default)]
pub(super) struct Gallery {
    group: Option<usize>,
    dark: Option<bool>,
    scroll: ScrollHandle,
    project: Option<Entity<PreviewProject>>,
    entry_focus: std::collections::BTreeMap<usize, FocusHandle>,
}

impl Gallery {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            entry_focus: (0..SCENARIOS.len())
                .filter(|&scene| fixture_page_scene(scene))
                .map(|scene| (scene, cx.focus_handle().tab_stop(true)))
                .collect(),
            ..Self::default()
        }
    }

    pub(super) fn reset_entry(&mut self) {
        self.project = None;
        self.scroll = ScrollHandle::new();
    }

    pub(super) fn project_is_open(&self) -> bool {
        self.project.is_some()
    }
}

fn label(key: &str) -> SharedString {
    crate::ui::state::i18n::global_i18n()
        .lookup(key)
        .unwrap_or_else(|| SharedString::from(key.to_owned()))
}

impl SettingsContentView {
    pub(super) fn render_preview(
        &self,
        c: &ThemeColors,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some(project) = &self.gallery.project {
            return div().size_full().min_h(px(0.)).child(project.clone());
        }
        if let Some(page) = cx.global::<SettingsPageState>().preview_page.as_ref() {
            return render_fixture_page(page, width, cx);
        }
        let dark = self.gallery.dark.unwrap_or(c.bg.l < 0.5);
        let c = self
            .gallery
            .dark
            .map_or(*c, |dark| ThemeColors::new(f32::from(dark), None));
        let chosen = self.gallery.group;
        let theme_selector = h_stack()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(14.))
            .bg(c.surface)
            .children([false, true].into_iter().map(|mode| {
                command(&c, ("preview-theme", usize::from(mode)), false)
                    .h(px(34.))
                    .px(px(10.))
                    .rounded(px(11.))
                    .border_color(transparent_black())
                    .bg(if dark == mode { c.paper } else { c.surface })
                    .child(themed_icon(
                        if mode {
                            lucide_gpui::icon!(moon)
                        } else {
                            lucide_gpui::icon!(sun)
                        },
                        16.,
                        c.text_primary,
                    ))
                    .child(if mode {
                        label("PreviewGallery.dark")
                    } else {
                        label("PreviewGallery.light")
                    })
                    .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                        if event.standard_click() {
                            view.gallery.dark = Some(mode);
                            cx.notify();
                        }
                    }))
            }));
        let header = h_stack()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .flex_wrap()
            .child(
                div()
                    .flex_1()
                    .min_w(px(170.))
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .text_color(c.text_secondary)
                    .child(t!("TopNav.preview_isolated")),
            )
            .child(theme_selector);
        let owner = cx.entity().downgrade();
        let filter_items = std::iter::once((None, t!("common.all")))
            .chain(
                GROUPS
                    .iter()
                    .enumerate()
                    .map(|(index, name)| (Some(index), label(name))),
            )
            .enumerate()
            .map(|(slot, (group, title))| {
                let owner = owner.clone();
                TabItem::new(
                    format!("preview-group-{slot}"),
                    title,
                    group == chosen,
                    move |_, cx| {
                        let _ = owner.update(cx, |view, cx| {
                            if view.gallery.group != group {
                                view.gallery.group = group;
                                cx.notify();
                            }
                        });
                    },
                )
            })
            .collect();
        let filters = Tabs::new(
            "preview-gallery-categories",
            &c.system_actions(),
            filter_items,
        )
        .section_tabs()
        .section_spacing(px(if width <= px(760.) { 17. } else { 26. }), px(42.));
        let wide = width >= px(748.);
        let sections = GROUPS
            .iter()
            .enumerate()
            .filter(|(group, _)| chosen.is_none_or(|choice| *group == choice))
            .map(|(group, title)| {
                section(&c, group, label(title), dark, wide, &owner, &self.gallery)
            });
        div().size_full().bg(c.bg).relative().child(
            div()
                .id((
                    "interface-preview-scroll",
                    chosen.map_or(0, |group| group + 1),
                ))
                .size_full()
                .overflow_y_scrollbar()
                .track_scroll(&self.gallery.scroll)
                .child(
                    h_stack().w_full().justify_center().child(
                        v_stack()
                            .w_full()
                            .max_w(px(1040.))
                            .min_w(px(0.))
                            .px(px(2.))
                            .pb(px(24.))
                            .gap(px(18.))
                            .child(header)
                            .child(filters)
                            .children(sections),
                    ),
                ),
        )
    }
}

fn section(
    c: &ThemeColors,
    group: usize,
    title: SharedString,
    dark: bool,
    wide: bool,
    owner: &WeakEntity<SettingsContentView>,
    gallery: &Gallery,
) -> Div {
    let source: Vec<_> = SCENARIOS
        .iter()
        .enumerate()
        .filter(|(_, scenario)| scenario.group == group)
        .collect();
    v_stack()
        .w_full()
        .min_w(px(0.))
        .pt(px(4.))
        .pb(px(9.))
        .child(
            div()
                .text_size(px(17.))
                .line_height(px(25.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(source.chunks(if wide { 2 } else { 1 }).map(|entries| {
            h_stack()
                .w_full()
                .gap(px(36.))
                .children(entries.iter().map(|&(index, scenario)| {
                    entry(
                        c,
                        index,
                        scenario,
                        dark,
                        owner.clone(),
                        gallery.entry_focus.get(&index).cloned(),
                        gallery.scroll.clone(),
                    )
                }))
                .when(wide && entries.len() == 1, |row| {
                    row.child(div().flex_1().min_w(px(0.)))
                })
        }))
}

fn entry(
    c: &ThemeColors,
    index: usize,
    scenario: &Scenario,
    dark: bool,
    owner: WeakEntity<SettingsContentView>,
    focus: Option<FocusHandle>,
    scroll: ScrollHandle,
) -> Stateful<Div> {
    let colors = *c;
    let entry_focus = focus.clone();
    h_stack()
        .id(("preview-scenario", index))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(64.))
        .px(px(5.))
        .py(px(10.))
        .gap(px(14.))
        .items_center()
        .border_b_1()
        .border_color(c.border)
        .when_some(focus.as_ref(), |row, focus| row.track_focus(focus))
        .when(focus.is_none(), |row| row.tab_index(0))
        .cursor_pointer()
        .hover(|style| style.text_color(c.accent_text))
        .focus_visible(|style| style.bg(c.accent_wash))
        .active(|style| style.bg(c.surface))
        .child(themed_icon(scenario.icon, 19., c.text_primary))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(label(scenario.key)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(c.text_secondary)
                        .truncate()
                        .child(label(scenario.detail)),
                ),
        )
        .child(themed_icon(
            if matches!(index, 10..=15 | 17 | 29..=35 | 45 | 46) {
                lucide_gpui::icon!(chevron_right)
            } else {
                lucide_gpui::icon!(panels_top_left)
            },
            16.,
            c.text_secondary,
        ))
        .on_click(move |event, window, cx| {
            if !event.standard_click() {
                return;
            }
            if index == 10 {
                let parent = owner.clone();
                let back = Rc::new(move |cx: &mut App| {
                    let _ = parent.update(cx, |view, cx| {
                        view.gallery.project = None;
                        cx.notify();
                    });
                });
                let _ = owner.update(cx, |view, cx| {
                    let project = cx.new(|cx| PreviewProject::new(colors, back, cx));
                    let focus = project.read(cx).focus.clone();
                    view.gallery.project = Some(project);
                    window.on_next_frame(move |window, cx| window.focus(&focus, cx));
                    cx.notify();
                });
            } else if let Some(return_focus) = entry_focus.clone() {
                let focus = cx.focus_handle().tab_stop(true);
                let page = PreviewPage {
                    choice: Dialog { scene: index, dark },
                    step: 0,
                    focus: focus.clone(),
                    return_focus,
                    gallery_scroll: scroll.clone(),
                    return_offset: scroll.offset(),
                    credits_from_about: false,
                };
                cx.update_global(|state: &mut SettingsPageState, _| {
                    state.preview_dialog = None;
                    state.preview_page = Some(page);
                });
                window.on_next_frame(move |window, cx| window.focus(&focus, cx));
            } else {
                open(Dialog { scene: index, dark }, 0, cx);
            }
        })
}

fn close_page(window: &mut Window, cx: &mut App) {
    let page = cx.update_global(|settings: &mut SettingsPageState, _| {
        if settings.preview_dialog.is_some() {
            None
        } else if let Some(page) = settings.preview_page.as_mut() && page.credits_from_about {
            page.choice.scene = 45;
            page.credits_from_about = false;
            None
        } else {
            settings.preview_page.take()
        }
    });
    let Some(page) = page else {
        return;
    };
    page.gallery_scroll.set_offset(page.return_offset);
    window.on_next_frame(move |window, cx| {
        page.gallery_scroll.set_offset(page.return_offset);
        window.focus(&page.return_focus, cx);
    });
}

fn render_plugin_project_example(page: &PreviewPage, width: Pixels, c: &ThemeColors) -> Div {
    use crate::ui::components::plugin_project as ui;
    use ui::Section::{Overview, Permissions, Versions};
    let choice = page.choice;
    let update = choice.scene == 14;
    let incompatible = choice.scene == 15;
    let (name, subtitle, story, usage, publisher, status, downloads, stars, version, local, id, date, size, icon, ink, tags) =
        match choice.scene {
            13 => ("WorldPort", "在 Java 版和基岩版之间转换世界存档。",
                "在游戏库中选择地图，从更多操作打开世界转换。选择转换方向与输出位置，原始存档会继续保留。",
                "游戏库 → 地图 → 更多 → 转换世界", "WorldPort Team", t!("DownloadPage.plugins_community"),
                "32,131", "425", "0.9.3", t!("PluginSettings.project_not_installed"), "bmcbl.worldport", "2026-09-11", "7.2 MB",
                lucide_gpui::icon!(globe), 0x8252d1, ["世界", "存档转换"]),
            14 => ("CheckNat", "检查 NAT 类型与联机条件。",
                "从工具箱开始测试，查看网络类型及联机服务状态。可在诊断中心查看结果。",
                "工具箱 → CheckNat → 检测", "Community Lab", t!("DownloadPage.plugins_verified"),
                "19,890", "93", "1.2.0", "1.1.0".into(), "bmcbl.checknat", "2026-10-10", "8.0 MB",
                lucide_gpui::icon!(radio), 0x188663, ["联机", "网络检测"]),
            _ => ("Storage Report", "按实例整理存储占用。", "按实例整理存储占用。",
                "设置 → 存储", "Oak Studio", t!("DownloadPage.plugins_community"),
                "6,847", "10", "3.0.0", t!("PluginSettings.project_not_installed"), "bmcbl.storage", "2026-11-05", "12.0 MB",
                lucide_gpui::icon!(hard_drive), 0x188663, ["工具", "存储"]),
        };
    let set_section = move |section, cx: &mut App| {
        cx.update_global(|state: &mut SettingsPageState, _| {
            if let Some(active) = state.preview_page.as_mut() && active.choice == choice {
                active.step = section as usize;
            }
        });
    };
    let section = [Overview, Permissions, Versions][page.step.min(2)];
    let target = if incompatible { "≥ 0.3.0" } else { "≥ 0.2.0" };
    let body = match section {
        Overview => {
            let copy = |text: &'static str| div().text_size(px(14.)).line_height(relative(1.9)).child(text);
            let content = v_stack().w_full().gap(px(10.)).child(copy(story))
                .child(div().mt(px(12.)).child(ui::heading(t!("PluginSettings.market_usage"))))
                .child(copy(usage));
            let info = ui::Info {
                facts: vec![
                    (t!("PluginSettings.project_local_version"), local.clone()),
                    (label("PluginSettings.market_launcher"), target.into()),
                    (label("PluginSettings.market_platform"), "Windows · x64".into()),
                    (t!("PluginSettings.project_id"), id.into()),
                ],
                downloads: Some(downloads.into()),
                stars: Some(stars.into()),
            };
            ui::overview(c, width, content, tags.into_iter().map(str::to_owned).collect(), info,
                move |cx| set_section(Permissions, cx))
        }
        Permissions => {
            let mut list = v_stack().w_full();
            if update {
                list = list.child(ui::permission(c, lucide_gpui::icon!(network), t!("PluginSettings.project_network"),
                    label("PluginSettings.market_network_example")));
            } else if !incompatible {
                list = list.child(ui::permission(c, lucide_gpui::icon!(folder_open),
                    label("PreviewGallery.sample_save_access"), label("PreviewGallery.sample_save_access_detail")));
            }
            list.child(ui::permission(c, lucide_gpui::icon!(hard_drive),
                label("PreviewGallery.sample_plugin_directory"), label("PreviewGallery.sample_plugin_directory_detail")))
        }
        Versions => ui::versions(c, vec![
            (t!("PluginSettings.market_package"), format!("{id}-{version}.bplugin").into()),
            (t!("PluginSettings.market_version"), version.into()),
            (label("PluginSettings.market_updated"), date.into()),
            (t!("PluginSettings.market_size"), size.into()),
            (label("PluginSettings.market_platform"), "Windows · x64".into()),
            (label("PluginSettings.market_launcher"), target.into()),
            (t!("PluginSettings.project_local_version"), local),
        ]),
    };
    let size = ui::cover_size(width);
    let ink: Hsla = rgb(ink).into();
    let cover = center().size(size).flex_none().rounded(px(crate::ui::theme::tokens::radius::MD))
        .bg(ink.alpha(0.11)).child(themed_icon(icon, 24., ink));
    let action = ui::action(c, if incompatible { t!("DownloadPage.plugins_incompatible") } else if update {
        t!("DownloadPage.plugins_update")
    } else { t!("DownloadPage.plugins_install") }, lucide_gpui::icon!(download), !incompatible,
        move |_, cx| open(Dialog { scene: 22, ..choice }, usize::from(update), cx));
    let back = ui::back(c, t!("TopNav.interface_preview")).track_focus(&page.focus)
        .on_click(|event, window, cx| { if event.standard_click() { close_page(window, cx); } });
    div().size_full().min_h(px(0.)).bg(c.bg).text_color(c.text_primary)
        .px(crate::ui::components::tabs::section_content_inset(width))
        .on_key_down(|event, window, cx| {
            if event.keystroke.key.as_str() == "escape" && !event.keystroke.modifiers.modified()
                && cx.global::<SettingsPageState>().preview_dialog.is_none()
            {
                close_page(window, cx);
                cx.stop_propagation();
            }
        })
        .child(ui::page(c, width, name.into(), subtitle.into(), cover, action,
            format!("{publisher} · {status} · v{version}").into(),
            section, body, back, Some(t!("PluginSettings.market_sample")), set_section))
}

fn render_fixture_page(page: &PreviewPage, width: Pixels, cx: &App) -> Div {
    let choice = page.choice;
    let c = ThemeColors::new(f32::from(choice.dark), None);
    let system = c.system_actions();
    if matches!(choice.scene, 13..=15) { return render_plugin_project_example(page, width, &c); }
    let scenario = &SCENARIOS[choice.scene];
    let about = matches!(choice.scene, 45 | 46);
    let agreement = cx
        .global::<crate::ui::state::agreement::AgreementState>()
        .cached_document();
    let inset = crate::ui::components::tabs::section_content_inset(width);
    let title = h_stack()
        .w_full()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .pt(px(19.))
        .pb(px(6.))
        .child(
            crate::ui::components::button::icon_action_with_hover(
                &c,
                "preview-fixture-page-back",
                lucide_gpui::icon!(chevron_left),
                Some(c.surface_hover),
            )
            .track_focus(&page.focus)
            .on_click(|event, window, cx| {
                if event.standard_click() {
                    close_page(window, cx);
                }
            }),
        )
        .child(crate::ui::components::page_shell::page_title(
            if choice.scene == 45 { t!("Settings.tabs.about") } else { label(scenario.key) },
        ));
    let action = match choice.scene {
        11 | 12 => Some(21),
        29 => Some(30),
        _ => None,
    };
    v_stack()
        .size_full()
        .min_h(px(0.))
        .min_w(px(0.))
        .px(inset)
        .bg(c.bg)
        .text_color(c.text_primary)
        .on_key_down(|event, window, cx| {
            if event.keystroke.key.as_str() == "escape"
                && !event.keystroke.modifiers.modified()
                && cx.global::<SettingsPageState>().preview_dialog.is_none()
            {
                close_page(window, cx);
                cx.stop_propagation();
            }
        })
        .child(title)
        .child(
            div()
                .id(("preview-fixture-page-scroll", choice.scene))
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .child(
                    h_stack().w_full().justify_center().child(
                        v_stack()
                            .w_full()
                            .max_w(super::about::content_width(choice.scene == 46))
                            .min_w(px(0.))
                            .gap(px(18.))
                            .pb(px(24.))
                            .when(!about, |body| body
                                .child(div().text_size(px(13.)).line_height(px(19.))
                                    .text_color(c.text_secondary).child(t!("TopNav.preview_isolated")))
                                .child(fixtures::body(&c, choice, page.step, &agreement)))
                            .when(about, |body| {
                                body.pt(px(12.)).child(super::about::render_preview_page(
                                    &c, width, choice.scene == 46, about_examples::dependency_count(),
                                    move |intent, cx| about_preview_action(intent, choice, cx),
                                ))
                            })
                            .when_some(action, |body, scene| {
                                body.child(
                                    h_stack().justify_end().child(
                                        command(&system, "preview-fixture-related", false)
                                            .child(label(SCENARIOS[scene].key))
                                            .on_click(move |event, _, cx| {
                                                if event.standard_click() {
                                                    let step = if choice.scene == 12 { mod_install_sample::NATIVE } else { 0 };
                                                    open(Dialog { scene, ..choice }, step, cx);
                                                }
                                            }),
                                    ),
                                )
                            })
                            .when(matches!(choice.scene, 32..=35), |body| {
                                body.child(
                                    h_stack()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .text_color(c.text_secondary)
                                                .child(format!("{} / 4", page.step + 1)),
                                        )
                                        .child(fixtures::primary(&c, choice, page.step)),
                                )
                            }),
                    ),
                ),
        )
}

fn about_preview_action(intent: super::about::AboutIntent, choice: Dialog, cx: &mut App) {
    use super::about::AboutIntent;
    match intent {
        AboutIntent::Credits => cx.update_global(|settings: &mut SettingsPageState, _| {
            if let Some(page) = settings.preview_page.as_mut() {
                page.choice.scene = 46;
                page.credits_from_about = true;
            }
        }),
        AboutIntent::Sponsors => open(Dialog { scene: 47, ..choice }, 0, cx),
        AboutIntent::Dependencies => open(Dialog { scene: 51, ..choice }, 0, cx),
        AboutIntent::Agreement => open(Dialog { scene: 0, ..choice }, 0, cx),
        AboutIntent::Guide => open(Dialog { scene: 2, ..choice }, 0, cx),
        AboutIntent::OpenLink(_) | AboutIntent::Update => {
            crate::ui::components::toast::success(cx, t!("TopNav.preview_isolated"));
        }
    }
}

fn open(dialog: Dialog, step: usize, cx: &mut App) {
    if dialog.scene == 39 {
        fixtures::maintenance::start_network(dialog, cx);
        return;
    }
    let share = (dialog.scene == 16 && cx.global::<SettingsPageState>().preview_share_import.is_none())
        .then(|| cx.new(|cx| crate::ui::views::download::curseforge::ShareImport::new(true, cx)));
    cx.update_global(|state: &mut SettingsPageState, _| {
        if let Some(share) = share {
            state.preview_share_import = Some(share);
        }
        if let Some(page) = state.preview_page.as_mut()
            && page.choice == dialog
        {
            page.step = step;
            return;
        }
        if dialog.scene <= 1
            && state
                .preview_dialog
                .is_none_or(|(prior, _)| prior != dialog)
        {
            state.preview_agreement_scroll = ScrollHandle::new();
        }
        state.preview_dialog = Some((dialog, step));
    });
}

fn close(cx: &mut App) {
    cx.update_global(|state: &mut SettingsPageState, _| {
        state.preview_dialog = None;
        state.preview_share_import = None;
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScenarioShell {
    Compact,
    Wide,
    RightSheet,
}

impl ScenarioShell {
    // Zero-based gallery order; use the final HTML geometry, not the content
    // category (e.g. Share Link and the other Explore fixtures are not wide).
    fn for_scene(scene: usize) -> Self {
        match scene {
            24 | 42 | 43 => Self::RightSheet,
            40 | 41 | 47..=51 => Self::Wide,
            _ => Self::Compact,
        }
    }

    fn width(self) -> Pixels {
        px(match self {
            Self::Compact => 472.,
            Self::Wide => 650.,
            Self::RightSheet => 530.,
        })
    }

    fn container(self, c: &ThemeColors) -> Div {
        let width = self.width();
        let shell = dialog::container(c, width);
        match self {
            Self::RightSheet => shell
                .size_full()
                .max_h_full()
                .rounded(px(0.))
                .rounded_l(px(22.)),
            _ => shell.w(width).max_w(relative(0.94)),
        }
    }

    fn options(self, handle: modal::DismissHandle) -> modal::DismissOptions {
        let opts = modal::DismissOptions::default().with_handle(handle);
        match self {
            Self::RightSheet => opts.right_sheet(self.width()),
            _ => opts,
        }
    }
}

pub(super) fn overlay(
    app_colors: &ThemeColors,
    (choice, step): (Dialog, usize),
    agreement: Arc<crate::ui::components::markdown::Document>,
    viewport: (Pixels, Pixels),
    state: &SettingsPageState,
) -> AnyElement {
    if choice.scene <= 1 {
        return crate::ui::overlays::user_agreement::render(
            agreement,
            viewport.0,
            viewport.1,
            f32::from(choice.dark),
            None,
            t!("UserAgreement.title"),
            t!("UserAgreement.accept_button"),
            state.preview_agreement_scroll.clone(),
            step > 0,
            crate::ui::overlays::user_agreement::UserAgreementModalOptions::preview(
                choice.scene == 0,
                close,
                check_preview_agreement,
            ),
        )
        .into_any_element();
    }
    #[cfg(windows)]
    if choice.scene == 9 {
        return preview_migration(choice, step);
    }

    let Some(scenario) = SCENARIOS.get(choice.scene) else {
        return div().into_any_element();
    };
    let c = ThemeColors::new(f32::from(choice.dark), None);
    if choice.scene == 42 {
        return super::launcher::logs::sheet(&c, app_colors.backdrop, state, true, close);
    }
    if choice.scene == 16 {
        let Some(share) = state.preview_share_import.clone() else {
            return Empty.into_any_element();
        };
        let c = ThemeColors { backdrop: app_colors.backdrop, ..c };
        return crate::ui::views::download::curseforge::render_share_import(&c, share, Rc::new(|id, cx| {
            close(cx);
            if id.is_some() {
                crate::ui::components::toast::push(cx, t!("TopNav.preview_isolated"));
            }
        }));
    }
    if choice.scene == 21 {
        return mod_install_sample::overlay(&c, app_colors.backdrop, choice, step, viewport);
    }
    if install_samples::handles(choice.scene) {
        return install_samples::overlay(&c, app_colors.backdrop, choice, step, viewport.0);
    }
    if choice.scene == 26 {
        return launch_fixture::render(&c, app_colors.backdrop, choice, step);
    }
    if choice.scene == 27 {
        return crate::ui::views::tasks::preview_task_details(
            &c, app_colors.backdrop, close,
            move |cx| open(Dialog { scene: 43, ..choice }, 0, cx),
        );
    }
    if choice.scene == 2 {
        return crate::ui::onboarding::preview(c, close);
    }
    if matches!(choice.scene, 3..=8) {
        return first_use::render(&c, app_colors.backdrop, choice, step);
    }
    if choice.scene == 44 {
        return crate::ui::main_window::notification_preview(
            &c,
            app_colors.backdrop,
            close,
            move |scene, cx| {
                open(Dialog { scene, ..choice }, 0, cx);
            },
        );
    }
    if matches!(choice.scene, 47..=51) {
        return about_examples::render(&c, app_colors.backdrop, choice, step, viewport.1);
    }
    let footer = match choice.scene {
        37..=41 => Some(fixtures::maintenance::footer(&c, choice)),
        28 | 30 | 36 => Some(fixtures::task_map::footer(&c, choice)),
        0 | 2..=4 | 6 | 18..=24 | 32..=35 | 47..=48 | 50 => {
            Some(dialog::actions(&c, div(), fixtures::primary(&c, choice, step)))
        }
        _ => None,
    };
    let placement = ScenarioShell::for_scene(choice.scene);
    let handle = modal::DismissHandle::new();
    let title_close = handle.clone();
    let shell = placement
        .container(&c)
        .when(choice.scene == 37, |card| card.max_h(viewport.1 * 0.90))
        .child(dialog::title_bar(&c, fixtures::task_map::title(choice.scene, step).or_else(|| fixtures::maintenance::report_title(choice.scene)).unwrap_or_else(|| label(scenario.key)), move |cx| {
            title_close.dismiss(cx)
        }))
        .child(
            div()
                .id(("preview-scenario-content", choice.scene))
                .min_h(px(0.))
                .flex_shrink()
                .when(placement == ScenarioShell::RightSheet, |body| body.flex_1())
                .px(px(if matches!(choice.scene, 28 | 30 | 36 | 38) { 24. } else { 22. }))
                .pt(px(if matches!(choice.scene, 28 | 30 | 36 | 38) { 6. } else { 12. }))
                .pb(px(if matches!(choice.scene, 28 | 30 | 36 | 38) { 18. } else { 17. }))
                .overflow_y_scrollbar()
                .child(fixtures::body(&c, choice, step, &agreement)),
        )
        .children(footer);
    modal::dismissible_layer(
        shell,
        app_colors.backdrop,
        Rc::new(close),
        placement.options(handle),
    )
}

fn check_preview_agreement(_window: &mut Window, cx: &mut App) {
    let state = cx.global::<SettingsPageState>();
    let Some((choice, step)) = state.preview_dialog else {
        return;
    };
    if choice.scene == 0
        && step == 0
        && crate::ui::state::agreement::scroll_reached_end(&state.preview_agreement_scroll)
    {
        open(choice, 1, cx);
    }
}

#[cfg(windows)]
fn preview_migration(choice: Dialog, step: usize) -> AnyElement {
    use crate::ui::overlays::storage_migration;
    let colors = ThemeColors::new(f32::from(choice.dark), None);
    let migrate: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| {
        open(choice, 1, cx);
        cx.spawn(async move |cx| {
            for stage in 2..=4 {
                Timer::after(std::time::Duration::from_millis(420)).await;
                let keep_going = cx
                    .update(|cx| {
                        if cx.global::<SettingsPageState>().preview_dialog
                            != Some((choice, stage - 1))
                        {
                            return false;
                        }
                        open(choice, stage, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    });
    storage_migration::preview(&colors, step, Rc::new(close), migrate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn only_the_measured_non_naturalist_scenes_use_fixture_pages() {
        assert_eq!(
            (0..SCENARIOS.len())
                .filter(|&scene| fixture_page_scene(scene))
                .collect::<Vec<_>>(),
            [11, 12, 13, 14, 15, 17, 29, 31, 32, 33, 34, 35, 45, 46]
        );
    }

    #[::core::prelude::v1::test]
    fn measured_gallery_dialog_profiles_match_final_html() {
        let cases = |shell| {
            (0..SCENARIOS.len())
                .filter(|&scene| ScenarioShell::for_scene(scene) == shell)
                .collect::<Vec<_>>()
        };
        assert_eq!(cases(ScenarioShell::RightSheet), [24, 42, 43]);
        assert_eq!(cases(ScenarioShell::Wide), [40, 41, 47, 48, 49, 50, 51]);
        assert_eq!(ScenarioShell::Compact.width(), px(472.));
        assert_eq!(ScenarioShell::Wide.width(), px(650.));
        assert_eq!(ScenarioShell::RightSheet.width(), px(530.));
    }

    #[::core::prelude::v1::test]
    fn gallery_has_all_reference_groups_and_cases() {
        let counts = (0..GROUPS.len())
            .map(|group| {
                SCENARIOS
                    .iter()
                    .filter(|scene| scene.group == group)
                    .count()
            })
            .collect::<Vec<_>>();
        assert_eq!(counts, [10, 8, 11, 8, 8, 7]);
        assert_eq!(
            SCENARIOS
                .iter()
                .map(|scene| scene.key)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            52
        );
    }
}
