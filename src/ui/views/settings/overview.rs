use crate::core::bedrock_auth::{AuthSnapshot, XboxProfile};
use crate::ui::components::icon::themed_icon;
use crate::ui::navigation::{self, AppRoute};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::state::{SettingsPageState, SettingsTab};
use super::{game, tabs};

pub(super) fn surface(c: &ThemeColors) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .rounded(px(16.))
        .border_1()
        .border_color(c.border)
        .bg(c.paper)
        .overflow_hidden()
}

pub(super) fn group_stack() -> Div {
    v_stack().w_full().min_w(px(0.)).gap(px(25.))
}

pub(super) fn group(title: SharedString, content: impl IntoElement) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(11.))
        .child(
            div()
                .text_size(px(17.))
                .line_height(px(25.5))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(content)
}

fn icon(c: &ThemeColors, glyph: &'static str) -> AnyElement {
    themed_icon(glyph, 21., c.text_primary).into_any_element()
}

fn account_avatar(c: &ThemeColors, profile: Option<&XboxProfile>) -> AnyElement {
    div()
        .size(px(48.))
        .flex_none()
        .rounded(px(8.))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(c.surface)
        .child(
            match profile.and_then(|profile| profile.avatar_url.as_ref()) {
                Some(path) => img(std::path::PathBuf::from(path))
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => icon(c, lucide_gpui::icon!(circle_user_round)),
            },
        )
        .into_any_element()
}

fn row(
    c: &ThemeColors,
    id: &'static str,
    avatar: AnyElement,
    title: SharedString,
    description: SharedString,
    badge: Option<SharedString>,
    divided: bool,
    select: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    h_stack()
        .id(id)
        .w_full()
        .min_h(px(67.))
        .px(px(19.))
        .py(px(10.))
        .items_center()
        .gap(px(15.))
        .cursor_pointer()
        .tab_index(0)
        .when(divided, |row| row.border_t_1().border_color(c.border))
        .hover(|style| style.bg(c.surface_hover))
        .focus_visible(|style| style.bg(c.accent_wash))
        .active(|style| style.opacity(0.8))
        .child(avatar)
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(title),
                )
                .when(!description.is_empty(), |label| {
                    label.child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(c.text_secondary)
                            .truncate()
                            .child(description),
                    )
                }),
        )
        .when_some(badge, |row, value| {
            row.child(
                div()
                    .flex_none()
                    .text_size(px(13.))
                    .text_color(c.accent_text)
                    .child(value),
            )
        })
        .child(themed_icon(
            lucide_gpui::icon!(chevron_right),
            17.,
            c.text_secondary,
        ))
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                select(cx);
            }
        })
}

pub(super) fn render(
    c: &ThemeColors,
    state: &SettingsPageState,
    account: Option<&AuthSnapshot>,
) -> Div {
    use SettingsTab::*;
    let account_profile = account.and_then(|snapshot| {
        let id = snapshot.active_account_id.as_deref()?;
        snapshot
            .profile
            .as_ref()
            .filter(|profile| profile.xuid == id)
            .or_else(|| snapshot.accounts.iter().find(|profile| profile.xuid == id))
    });
    let account_name = account_profile.map_or_else(
        || t!("Auth.manage_accounts"),
        |profile| profile.display_name.clone().into(),
    );
    let target = |id, tab, glyph, detail, divided| {
        row(
            c,
            id,
            icon(c, glyph),
            tabs::title(tab, false),
            detail,
            None,
            divided,
            move |cx| tabs::select(tab, cx),
        )
    };
    let game = surface(c)
        .child(game::visibility_setting(c, state))
        .child(game::keep_package_setting(c, state))
        .child(row(
            c,
            "settings-game-compat",
            icon(c, lucide_gpui::icon!(gamepad_2)),
            t!("Settings.compatibility"),
            SharedString::default(),
            Some("UWP".into()),
            true,
            |cx| {
                tabs::select(Game, cx);
                cx.update_global(|s: &mut SettingsPageState, _| {
                    s.expanded.insert("game-compatibility");
                });
            },
        ));
    #[cfg(target_os = "linux")]
    let game = game.child(target(
        "settings-destination-proton",
        ProtonGdk,
        lucide_gpui::icon!(cpu),
        t!("SettingsOverview.proton_detail"),
        true,
    ));

    group_stack()
        .child(surface(c).child(row(
            c,
            "settings-account",
            account_avatar(c, account_profile),
            account_name,
            t!("Auth.microsoft_xbox"),
            None,
            false,
            |cx| navigation::set_route(cx, AppRoute::Account),
        )))
        .child(group(
            t!("TopNav.preferences"),
            surface(c)
                .child(target(
                    "settings-destination-appearance",
                    Customization,
                    lucide_gpui::icon!(palette),
                    t!("SettingsOverview.appearance_detail"),
                    false,
                ))
                .child(target(
                    "settings-destination-launcher",
                    Launcher,
                    lucide_gpui::icon!(settings_2),
                    t!("SettingsOverview.launcher_detail"),
                    true,
                ))
                .child(target(
                    "settings-destination-storage",
                    Storage,
                    lucide_gpui::icon!(hard_drive),
                    t!("SettingsOverview.storage_detail"),
                    true,
                ))
                .child(target(
                    "settings-destination-cloud",
                    CloudStorage,
                    lucide_gpui::icon!(cloud),
                    t!("CloudSaves.settings_subtitle"),
                    true,
                ))
                .child(target(
                    "settings-destination-plugins",
                    Plugins,
                    lucide_gpui::icon!(puzzle),
                    t!("SettingsOverview.plugins_detail"),
                    true,
                )),
        ))
        .child(group(t!("Settings.tabs.game"), game))
        .child(group(
            t!("TopNav.support"),
            surface(c)
                .child(row(
                    c,
                    "settings-overview-guide",
                    icon(c, lucide_gpui::icon!(book_open)),
                    t!("Settings.onboarding.title"),
                    SharedString::default(),
                    Some(t!("AboutSection.guide")),
                    false,
                    crate::ui::onboarding::reopen,
                ))
                .child(row(
                    c,
                    "settings-overview-diagnostics",
                    icon(c, lucide_gpui::icon!(activity)),
                    t!("Settings.diagnostics"),
                    SharedString::default(),
                    None,
                    true,
                    |cx| crate::ui::views::tools::open_diagnostics(cx, true),
                ))
                .child(target(
                    "settings-destination-about",
                    About,
                    lucide_gpui::icon!(info),
                    format!("BMCBL {}", crate::utils::app_info::version()).into(),
                    true,
                ))
                .child(row(
                    c,
                    "settings-destination-credits",
                    icon(c, lucide_gpui::icon!(heart)),
                    t!("AboutSection.thanks.title"),
                    t!("SettingsOverview.credits_detail"),
                    None,
                    true,
                    |cx| {
                        tabs::select(About, cx);
                        cx.update_global(|s: &mut SettingsPageState, _| s.credits = true);
                    },
                ))
                .child(target(
                    "settings-destination-preview",
                    Preview,
                    lucide_gpui::icon!(panels_top_left),
                    t!("SettingsOverview.preview_detail"),
                    true,
                )),
        ))
}
