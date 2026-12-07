//! Game package sources for Android. Do not treat a Play Store URL as a download.
use crate::ui::{
    components::button::IconButton, theme::ThemeColors, views::manage::android_packages,
};
use gpui::{prelude::*, *};

const MINECRAFT_PLAY: &str = "https://play.google.com/store/apps/details?id=com.mojang.minecraftpe";

pub(super) fn render(cx: &App, colors: &ThemeColors) -> impl IntoElement {
    let (installed, checking, lookup_failed, busy) = android_packages::download_state(cx);
    let candidate = installed.filter(|game| game.has_known_signer() && game.version_code > 0);
    let reuse_version = candidate.as_ref().map(|game| game.version_code);

    div()
        .id("android-game-download-sources")
        .size_full()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(px(20.))
        .py(px(16.))
        .child(
            div()
                .text_size(px(21.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child("Minecraft"),
        )
        .child(
            div()
                .mt(px(6.))
                .text_size(px(13.))
                .text_color(colors.text_secondary)
                .child(t!("Android.game_download_help")),
        )
        .child(
            div()
                .mt(px(16.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(10.))
                .child(
                    IconButton::new("android-game-open-play", lucide_gpui::icon!(external_link))
                        .h(px(42.))
                        .px(px(10.))
                        .icon_color(colors.btn_primary_text)
                        .text_color(colors.btn_primary_text)
                        .bg(colors.accent)
                        .border_color(colors.accent)
                        .label(t!("Android.game_download_play"))
                        .on_click(|event, _, cx| {
                            if event.standard_click() {
                                cx.open_url(MINECRAFT_PLAY);
                            }
                        }),
                )
                .child(
                    IconButton::new("android-game-import-apks", lucide_gpui::icon!(folder_open))
                        .h(px(42.))
                        .px(px(10.))
                        .icon_color(colors.text_primary)
                        .text_color(colors.text_primary)
                        .border_color(colors.border)
                        .label(t!("Android.package_import"))
                        .disabled(busy)
                        .on_click(|event, window, cx| {
                            if event.standard_click() {
                                android_packages::pick(window, cx);
                            }
                        }),
                ),
        )
        .child(
            div()
                .mt(px(18.))
                .py(px(12.))
                .border_t_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(t!("Android.game_download_installed")),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(colors.text_secondary)
                        .child(if checking {
                            t!("Android.game_download_checking")
                        } else if lookup_failed {
                            t!("Android.game_download_check_failed")
                        } else if let Some(game) = &candidate {
                            format!("{} · {}", game.version, game.version_code).into()
                        } else {
                            t!("Android.game_download_not_found")
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            IconButton::new("android-game-reuse-installed", lucide_gpui::icon!(copy))
                                .h(px(42.))
                                .px(px(10.))
                                .icon_color(colors.text_primary)
                                .text_color(colors.text_primary)
                                .border_color(colors.border)
                                .label(t!("Android.game_download_reuse"))
                                .disabled(busy || checking || lookup_failed || reuse_version.is_none())
                                .on_click(move |event, _, cx| {
                                    if event.standard_click()
                                        && let Some(version) = reuse_version
                                    {
                                        android_packages::archive_installed(version, cx);
                                    }
                                }),
                        )
                        .child(
                            IconButton::new("android-game-refresh-installed", lucide_gpui::icon!(refresh_cw))
                                .size(px(42.))
                                .icon_color(colors.text_primary)
                                .border_color(colors.border)
                                .disabled(checking)
                                .on_click(|event, _, cx| {
                                    if event.standard_click() {
                                        android_packages::refresh(cx);
                                    }
                                }),
                        ),
                ),
        )
}
