use crate::ui::state::i18n::I18n;
use crate::ui::state::update::UpdateState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::SettingsPageState;
use crate::utils::app_info;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;

use crate::ui::components::{
    button::{ghost_button, icon_action, secondary_button, selectable},
    icon::themed_icon,
    tooltip::Tooltip,
};

mod dependencies;
pub(super) use dependencies::{dependency_row_contents, dependency_search_field, preview_dependencies};
pub(super) use sponsors::{sponsor_empty, sponsor_retry, sponsor_support_link};
mod sponsors;
mod update_flow;

const IMG_LOGO: &str = "images/logo.png";
const IMG_DEV: &str = "images/about/Chlna6666.jpg";
const IMG_FUFUHA: &str = "images/about/Fufuha.jpg";
const IMG_USTINIANA: &str = "images/about/Ustiniana1641.jpg";
const IMG_MCAPPX: &str = "images/about/MCAPPX.webp";
const IMG_MCIM: &str = "images/about/MCIM.png";
const IMG_BL_CORE: &str = "images/about/BedrockLauncher.Core.webp";
const IMG_EASYTIER: &str = "images/about/easytier.png";

pub(crate) const ABOUT_INTERACTION_PRELOAD_RESOURCES: &[&str] = &[
    IMG_LOGO,
    IMG_DEV,
    IMG_FUFUHA,
    IMG_USTINIANA,
    IMG_MCAPPX,
    IMG_MCIM,
    IMG_BL_CORE,
    IMG_EASYTIER,
];

const PROJECT: &str = "https://github.com/BMCBL/Better-Minecraft-Bedrock-Launcher";
const LICENSE: &str =
    "https://github.com/BMCBL/Better-Minecraft-Bedrock-Launcher/blob/master/LICENSE";
const CONTRIBUTORS: &str =
    "https://github.com/BMCBL/Better-Minecraft-Bedrock-Launcher/graphs/contributors";
const SUPPORT: &str = "https://afdian.com/a/Chlna6666";
const COPYRIGHT: &str = "© 2026 Chlna6666 and contributors";

#[derive(Clone, Copy)]
pub(super) enum AboutIntent {
    OpenLink(&'static str),
    Update,
    Guide,
    Credits,
    Sponsors,
    Agreement,
    Dependencies,
}

#[derive(Clone, Default)]
struct AboutActions(Option<Rc<dyn Fn(AboutIntent, &mut App)>>);

impl AboutActions {
    fn dispatch(&self, intent: AboutIntent, cx: &mut App) {
        if let Some(preview) = &self.0 {
            preview(intent, cx);
            return;
        }
        match intent {
            AboutIntent::OpenLink(url) => cx.open_url(url),
            AboutIntent::Update => {
                update_flow::spawn_manual_update_check(t!("AboutSection.update.no_update"), cx)
            }
            AboutIntent::Guide => {
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                crate::ui::onboarding::reopen(cx);
            }
            AboutIntent::Credits => cx.update_global(|s: &mut SettingsPageState, _| s.credits = true),
            AboutIntent::Sponsors => sponsors::open_sponsors_modal(cx),
            AboutIntent::Agreement => cx.update_global(|s: &mut SettingsPageState, _| {
                s.about_agreement_open = true;
                s.about_agreement_scroll_handle = ScrollHandle::new();
            }),
            AboutIntent::Dependencies => dependencies::open_dependencies_modal(cx),
        }
    }

    fn on(&self, intent: AboutIntent) -> impl Fn(&mut App) + 'static {
        let actions = self.clone();
        move |cx| actions.dispatch(intent, cx)
    }
}

pub(super) fn content_width(credits: bool) -> Pixels {
    px(if credits { 1120. } else { 880. })
}

pub(super) fn render_preview_page(
    c: &ThemeColors, width: Pixels, credits: bool, dependencies: usize,
    on_action: impl Fn(AboutIntent, &mut App) + 'static,
) -> Div {
    let actions = AboutActions(Some(Rc::new(on_action)));
    if credits {
        credits_page(c, width, &actions)
    } else {
        project(c, width, "DirectX 11".into(), false, dependencies, &actions)
    }
}

pub(super) fn render_about_tab(
    c: &ThemeColors,
    width: Pixels,
    engine: SharedString,
    state: &SettingsPageState,
    update: &UpdateState,
) -> Div {
    let actions = AboutActions::default();
    v_stack()
        .w_full()
        .min_w(px(0.))
        .when(state.credits, |page| page.px(px(12.)))
        .pt(px(12.))
        .pb(px(16.))
        .gap(px(14.))
        .child(if state.credits {
            credits_page(c, width, &actions)
        } else {
            project(c, width, engine, update.checking, dependencies::dependency_count(), &actions)
        })
}

fn project(c: &ThemeColors, width: Pixels, engine: SharedString, checking: bool, dependency_count: usize, actions: &AboutActions) -> Div {
    let version = app_info::version();
    let channel = match app_info::build_channel() {
        app_info::BuildChannel::Nightly => t!("common.preview"),
        app_info::BuildChannel::Stable => t!("common.release"),
    };
    let version_line = format!(
        "v{} · {channel} · {engine}",
        version.trim_start_matches('v')
    );
    let version_details = t!(
        "AboutSection.app.version",
        appVersion = version,
        renderEngine = engine.as_ref()
    );
    let metadata = Tooltip::new(version_details).attach(
        div()
            .id("about-version")
            .text_size(px(12.))
            .line_height(px(17.))
            .text_color(c.text_secondary)
            .child(version_line),
    );
    let compact = width <= px(760.);
    let badge = div()
        .size(px(if compact { 60. } else { 78. }))
        .flex_none()
        .child(img(IMG_LOGO).size_full().object_fit(ObjectFit::Contain));
    let brand = h_stack()
        .flex_1()
        .min_w(px(0.))
        .items_center()
        .gap(px(20.))
        .child(badge)
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(24.))
                        .line_height(px(29.))
                        .font_weight(FontWeight::BOLD)
                        .child("BMCBL"),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .text_color(c.text_secondary)
                        .child("Better Minecraft: Bedrock Launcher"),
                )
                .child(metadata),
        );
    let update = if checking {
        div()
            .flex_none()
            .h(px(36.))
            .flex()
            .items_center()
            .gap(px(7.))
            .px(px(9.))
            .text_size(px(13.))
            .text_color(c.text_secondary)
            .child(themed_icon(
                lucide_gpui::icon!(refresh_cw),
                15.,
                c.text_secondary,
            ))
            .child(t!("AboutSection.app.checking"))
            .into_any_element()
    } else {
        secondary_button(c, "check-update", "")
            .child(themed_icon(
                lucide_gpui::icon!(refresh_cw),
                15.,
                c.text_secondary,
            ))
            .child(t!("AboutSection.app.official"))
            .on_click({
                let update = actions.on(AboutIntent::Update);
                move |_, _, cx| update(cx)
            })
            .into_any_element()
    };
    let identity = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .gap(px(14.))
        .pt(px(3.))
        .pb(px(13.))
        .when(compact, |s| s.flex_col().items_start())
        .when(!compact, |s| s.items_center())
        .child(brand)
        .child(update);
    let project_rows = super::overview::surface(c).child(pref_row(
        c,
        t!("AboutPage.source"),
        external(c, "GitHub".into(), PROJECT, actions),
        false,
    ));
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    let project_rows = project_rows.child(pref_row(
        c,
        t!("Settings.onboarding.title"),
        text_action(
            c,
            "settings-reopen-onboarding",
            t!("AboutPage.reopen"),
            actions.on(AboutIntent::Guide),
        ),
        true,
    ));
    let project_rows = project_rows
        .child(pref_row(
            c,
            t!("AboutSection.people"),
            text_action(
                c,
                "about-open-credits",
                t!("AboutSection.thanks.title"),
                actions.on(AboutIntent::Credits),
            ),
            true,
        ))
        .child(pref_row(
            c,
            t!("AboutSection.support"),
            text_action(
                c,
                "about-sponsors",
                t!("AboutPage.sponsors"),
                actions.on(AboutIntent::Sponsors),
            ),
            true,
        ));

    let dependency_value = if dependency_count == 0 {
        t!("AboutSection.dependencies.title")
    } else {
        t!("AboutPage.dependency_count", count = dependency_count)
    };
    let legal_rows = super::overview::surface(c)
        .child(pref_row(
            c,
            t!("AboutPage.agreement"),
            text_action(c, "agreement", t!("AboutSection.common.view"), actions.on(AboutIntent::Agreement)),
            false,
        ))
        .child(pref_row(
            c,
            t!("AboutPage.license"),
            external(c, app_info::license().into(), LICENSE, actions),
            true,
        ))
        .child(pref_row(
            c,
            t!("AboutPage.fonts_and_dependencies"),
            text_action(
                c,
                "dependencies",
                dependency_value,
                actions.on(AboutIntent::Dependencies),
            ),
            true,
        ));
    super::overview::group_stack()
        .child(identity)
        .child(super::overview::group(
            t!("AboutSection.project"),
            project_rows,
        ))
        .child(
            v_stack()
                .w_full()
                .gap(px(10.))
                .child(super::overview::group(t!("AboutPage.legal"), legal_rows))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(c.text_secondary)
                        .child(COPYRIGHT),
                ),
        )
}

fn pref_row(c: &ThemeColors, title: SharedString, action: impl IntoElement, divided: bool) -> Div {
    super::rows::form_row_with_divider(c, divided)
        .child(div().flex_1().min_w(px(0.)).text_size(px(14.)).child(title))
        .child(action)
}

fn text_action(
    c: &ThemeColors,
    id: &'static str,
    label: SharedString,
    activate: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let system = c.system_actions();
    ghost_button(&system, id, label)
        .h(px(32.))
        .px(px(5.))
        .gap(px(4.))
        .text_color(system.accent_text)
        .child(themed_icon(
            lucide_gpui::icon!(chevron_right),
            15.,
            system.accent_text,
        ))
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                activate(cx);
            }
        })
}

fn external(c: &ThemeColors, label: SharedString, url: &'static str, actions: &AboutActions) -> Stateful<Div> {
    let follow = actions.on(AboutIntent::OpenLink(url));
    let system = c.system_actions();
    ghost_button(&system, url, label)
        .h(px(32.))
        .px(px(5.))
        .gap(px(4.))
        .text_color(system.accent_text)
        .child(themed_icon(
            lucide_gpui::icon!(arrow_up_right),
            14.,
            system.accent_text,
        ))
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                follow(cx);
            }
        })
}

fn subtitle(c: &ThemeColors, title: SharedString) -> Div {
    div()
        .text_size(px(17.))
        .line_height(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c.text_primary)
        .child(title)
}

fn person(
    c: &ThemeColors,
    name: &'static str,
    role: SharedString,
    avatar: &'static str,
    url: Option<&'static str>,
    actions: &AboutActions,
) -> Div {
    let title = if let Some(url) = url {
        external(c, name.into(), url, actions)
            .px_0()
            .h(px(25.))
            .justify_start()
            .text_color(c.text_primary)
            .into_any_element()
    } else {
        div()
            .text_size(px(14.))
            .line_height(px(24.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(name)
            .into_any_element()
    };
    h_stack()
        .min_w(px(0.))
        .flex_1()
        .items_center()
        .gap(px(11.))
        .child(
            img(avatar)
                .size(px(52.))
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .flex_none(),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(title)
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(c.text_secondary)
                        .child(role),
                ),
        )
}

fn credit_link(
    c: &ThemeColors,
    name: &'static str,
    role: SharedString,
    url: &'static str,
    portrait: Option<&'static str>,
    actions: &AboutActions,
) -> Stateful<Div> {
    let follow = actions.on(AboutIntent::OpenLink(url));
    let picture = match portrait {
        Some(path) => img(path)
            .size(px(32.))
            .rounded(px(7.))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => themed_icon(lucide_gpui::icon!(box), 23., c.text_secondary).into_any_element(),
    };
    selectable(c, url)
        .min_w(px(0.))
        .flex_1()
        .flex()
        .items_center()
        .gap(px(13.))
        .py(px(15.))
        .px(px(4.))
        .min_h(px(75.))
        .border_b_1()
        .border_color(c.border)
        .child(center().size(px(35.)).flex_none().child(picture))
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
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(c.text_secondary)
                        .child(role),
                ),
        )
        .child(themed_icon(
            lucide_gpui::icon!(arrow_up_right),
            17.,
            c.text_secondary,
        ))
        .on_click(move |_, _, cx| follow(cx))
}

fn credits_page(c: &ThemeColors, width: Pixels, actions: &AboutActions) -> Div {
    let compact = width <= px(760.);
    let people = [
        (
            "Chlna6666",
            t!("AboutSection.dev.role"),
            IMG_DEV,
            Some("https://github.com/Chlna6666"),
        ),
        (
            "Fufuha",
            t!("AboutSection.thanks.fufuha"),
            IMG_FUFUHA,
            Some("https://space.bilibili.com/1798893653/"),
        ),
        (
            "Ustiniana1641",
            t!("AboutSection.thanks.ustiniana1641"),
            IMG_USTINIANA,
            None,
        ),
    ];
    let projects = [
        (
            "MCAPPX",
            t!("AboutSection.thanks.MCAPPX"),
            "https://www.mcappx.com/",
            Some(IMG_MCAPPX),
        ),
        (
            "MCIM",
            t!("AboutSection.thanks.mcim"),
            "https://www.mcimirror.top/",
            Some(IMG_MCIM),
        ),
        (
            "BedrockLauncher.Core",
            t!("AboutSection.thanks.bl_core"),
            "https://github.com/Round-Studio/BedrockLauncher.Core",
            Some(IMG_BL_CORE),
        ),
        (
            "MCMrARM / mc-w10-versiondb",
            t!("AboutSection.thanks.mcmrarm"),
            "https://github.com/MCMrARM/mc-w10-versiondb",
            None,
        ),
        (
            "GPUI / Zed",
            t!("AboutSection.thanks.gpui"),
            "https://github.com/zed-industries/zed",
            None,
        ),
        (
            "AppLifecycleOptOut",
            t!("AboutSection.thanks.uwp"),
            "https://github.com/Aetopia/AppLifecycleOptOut",
            None,
        ),
        (
            "EasyTier",
            t!("AboutSection.thanks.easytier"),
            "https://github.com/EasyTier/EasyTier",
            Some(IMG_EASYTIER),
        ),
    ];
    let contributors = h_stack()
        .w_full()
        .gap(px(10.))
        .flex_wrap()
        .items_center()
        .justify_between()
        .child(subtitle(c, t!("AboutSection.people")))
        .child(external(
            c,
            t!("AboutSection.thanks.contributors"),
            CONTRIBUTORS,
            actions,
        ));
    let support = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .gap(px(14.))
        .py(px(23.))
        .border_t_1()
        .border_b_1()
        .border_color(c.border)
        .mt(px(5.))
        .mb(px(16.))
        .when(compact, |row| row.flex_col().items_start())
        .when(!compact, |row| row.items_center())
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(6.))
                .child(subtitle(c, t!("AboutSection.thanks.community_title")))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(c.text_secondary)
                        .child(t!("AboutSection.thanks.community_preview_copy")),
                ),
        )
        .child(
            h_stack()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(
                    secondary_button(c, "sponsor-list", t!("AboutSection.thanks.sponsors"))
                        .on_click({
                            let show = actions.on(AboutIntent::Sponsors);
                            move |_, _, cx| show(cx)
                        }),
                )
                .child(external(c, t!("AboutSection.afdian"), SUPPORT, actions)),
        );
    let library = v_stack()
        .w_full()
        .children(projects.chunks(if compact { 1 } else { 2 }).map(|chunk| {
            h_stack()
                .w_full()
                .gap(px(36.))
                .children(chunk.iter().map(|(name, role, url, picture)| {
                    credit_link(c, name, role.clone(), url, *picture, actions)
                }))
                .when(!compact && chunk.len() == 1, |row| {
                    row.child(div().flex_1())
                })
        }));
    v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(16.))
        .child(contributors)
        .child(
            h_stack()
                .w_full()
                .gap(px(16.))
                .py(px(12.))
                .when(compact, |group| group.flex_col())
                .children(
                    people
                        .into_iter()
                        .map(|(name, role, avatar, url)| person(c, name, role, avatar, url, actions)),
                ),
        )
        .child(support)
        .child(subtitle(c, t!("AboutSection.libraries")))
        .child(library)
}

pub(super) fn render_sponsors_modal(
    colors: &ThemeColors,
    i18n: &I18n,
    settings: &SettingsPageState,
) -> AnyElement {
    sponsors::render_sponsors_modal(colors, i18n, settings)
}

pub(super) fn render_dependencies_modal(
    colors: &ThemeColors,
    i18n: &I18n,
    settings: &SettingsPageState,
    window_width: Pixels,
    window_height: Pixels,
) -> AnyElement {
    dependencies::render_dependencies_modal(colors, i18n, settings, window_width, window_height)
}

pub(super) fn render_engine_label(window: &Window) -> SharedString {
    let backend = gpui_backend_name();
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let _ = window;
        return SharedString::from(backend);
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let Some(gpu_specs) = window.gpu_specs() else {
            return SharedString::from(backend);
        };

        let device_name = gpu_specs.device_name.trim();
        if device_name.is_empty() {
            return SharedString::from(backend);
        }

        let software_suffix = if gpu_specs.is_software_emulated {
            " (software)"
        } else {
            ""
        };
        SharedString::from(format!("{backend} · {device_name}{software_suffix}"))
    }
}

fn gpui_backend_name() -> &'static str {
    match gpui::diagnostics::performance_metrics::snapshot().renderer_backend {
        gpui::RendererBackend::NovaOpenGl => "OpenGL 4.5",
        gpui::RendererBackend::NovaDx11 => "DirectX 11",
        gpui::RendererBackend::NovaDx12 => "DirectX 12",
        gpui::RendererBackend::NovaVulkan => "Vulkan",
        gpui::RendererBackend::NovaMetal => "Metal",
        gpui::RendererBackend::HeadlessTest => "Headless",
        gpui::RendererBackend::Auto => platform_backend_fallback_name(),
    }
}

fn platform_backend_fallback_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "DirectX 11"
    }

    #[cfg(target_os = "macos")]
    {
        "Metal"
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        "Vulkan"
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    )))]
    {
        "Unknown"
    }
}

fn icon_btn(
    c: &ThemeColors,
    title: SharedString,
    path: &'static str,
    enabled: bool,
    action: Rc<dyn Fn(&mut App)>,
) -> Stateful<Div> {
    Tooltip::new(title.clone()).attach(
        icon_action(c, title, path)
            .when(!enabled, |b| b.opacity(0.5).cursor_default())
            .when(enabled, |b| b.on_click(move |_, _, cx| action(cx))),
    )
}
