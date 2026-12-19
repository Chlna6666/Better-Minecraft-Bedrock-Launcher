use crate::old_ui::components::scroll::ScrollableElement as _;
use crate::old_ui::state::i18n::I18n;
use crate::old_ui::theme::ThemeColors;
use crate::old_ui::views::settings::state::{SettingsPageState, SettingsTab};
use gpui::*;

pub(super) fn refresh_gpu_adapters(cx: &mut App) {
    let should_refresh = cx.read_global(|state: &SettingsPageState, _cx| {
        state.tab == SettingsTab::Launcher && state.gpu_adapter_options.is_empty()
    });
    if !should_refresh {
        return;
    }

    let renderer_backend = cx.read_global(|state: &SettingsPageState, _cx| {
        crate::config::settings::normalize_renderer_backend(state.renderer_backend.as_ref())
    });
    refresh_gpu_adapters_for_backend(renderer_backend, cx);
}

pub(super) fn refresh_gpu_adapters_for_backend(renderer_backend: String, cx: &mut App) {
    cx.spawn(async move |cx| {
        let requested_renderer_backend = renderer_backend.clone();
        let adapters = crate::tasks::runtime::blocking::run_io(move || {
            #[cfg(target_os = "windows")]
            let backend = crate::app::renderer_backend_from_config(&renderer_backend);
            #[cfg(not(target_os = "windows"))]
            let backend = renderer_backend
                .parse::<gpui::RendererBackend>()
                .unwrap_or_default();
            gpui_platform::enumerate_gpu_adapters(backend)
                .into_iter()
                .map(|adapter| SharedString::from(adapter.name))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();

        let _ = cx.update_global(|state: &mut SettingsPageState, _cx| {
            let current_renderer_backend =
                crate::config::settings::normalize_renderer_backend(state.renderer_backend.as_ref());
            if current_renderer_backend != requested_renderer_backend {
                return;
            }
            state.gpu_adapter_options = adapters;
        });
    })
    .detach();
}

pub(super) fn render_tabs(
    colors: &ThemeColors,
    _i18n: &I18n,
    active: SettingsTab,
) -> impl IntoElement {
    let tab = |id: &'static str,
               icon: &'static str,
               label: SharedString,
               tab: SettingsTab,
               active: SettingsTab| {
        let is_active = tab == active;
        let bg = if is_active {
            Hsla {
                a: 0.16,
                ..colors.accent
            }
        } else {
            Hsla {
                a: 0.0,
                ..colors.surface
            }
        };
        let border = if is_active {
            Hsla {
                a: 0.34,
                ..colors.accent
            }
        } else {
            Hsla {
                a: 0.14,
                ..colors.border
            }
        };
        let fg = if is_active {
            colors.text_primary
        } else {
            colors.text_secondary
        };

        div()
            .id(id)
            .flex_shrink_0()
            .min_h(px(42.))
            .flex()
            .items_center()
            .gap(px(9.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(crate::old_ui::theme::tokens::radius::SM))
            .bg(bg)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .child(
                div().text_color(fg).child(
                    svg()
                        .path(icon)
                        .w(px(15.))
                        .h(px(15.))
                        .text_color(fg)
                        .opacity(if is_active { 1.0 } else { 0.72 }),
                ),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(if is_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::default()
                    })
                    .text_color(fg)
                    .child(label),
            )
            .hover(|this| {
                this.bg(Hsla {
                    a: 0.58,
                    ..colors.surface_hover
                })
            })
            .active(|this| {
                this.opacity(0.88).bg(Hsla {
                    a: 0.20,
                    ..colors.accent
                })
            })
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                let (changed, committed_blur) =
                    cx.update_global(|s: &mut SettingsPageState, _cx| {
                        if s.tab == tab {
                            return (false, None);
                        }
                        let committed_blur = s
                            .commit_background_blur_preview()
                            .then_some(s.background_blur);
                        s.tab = tab;
                        (true, committed_blur)
                    });
                if !changed {
                    return;
                }
                if let Some(blur) = committed_blur {
                    crate::old_ui::views::settings::common::spawn_persist_background_blur(blur, cx);
                }
                // SettingsPageView observes the committed tab and schedules any secondary work
                // exactly once after this visual transition frame.
            })
    };

    let container = div()
        .w_full()
        .rounded(px(crate::old_ui::theme::tokens::radius::MD))
        .bg(Hsla {
            a: 0.92,
            ..colors.settings_card_bg
        })
        .border_1()
        .border_color(Hsla {
            a: 0.20,
            ..colors.border
        })
        .p(px(7.))
        .flex()
        .min_w(px(0.))
        .overflow_x_scrollbar()
        .scrollbar_width(px(0.))
        .items_center()
        .gap(px(8.))
        .child(tab(
            "settings-tab-game",
            lucide_gpui::icon!(gamepad_2),
            t!("Settings.tabs.game"),
            SettingsTab::Game,
            active,
        ))
        .child(tab(
            "settings-tab-launcher",
            lucide_gpui::icon!(rocket),
            t!("Settings.tabs.launcher"),
            SettingsTab::Launcher,
            active,
        ));

    #[cfg(target_os = "linux")]
    let container = container.child(tab(
        "settings-tab-proton-gdk",
        lucide_gpui::icon!(box),
        SharedString::from("Proton-GDK"),
        SettingsTab::ProtonGdk,
        active,
    ));

    container
        .child(tab(
            "settings-tab-customize",
            lucide_gpui::icon!(palette),
            t!("Settings.tabs.customization"),
            SettingsTab::Customization,
            active,
        ))
        .child(tab(
            "settings-tab-cloud",
            lucide_gpui::icon!(cloud),
            t!("CloudSaves.settings_title"),
            SettingsTab::CloudStorage,
            active,
        ))
        .child(tab(
            "settings-tab-plugins",
            lucide_gpui::icon!(plug),
            t!("Settings.tabs.plugins"),
            SettingsTab::Plugins,
            active,
        ))
        .child(tab(
            "settings-tab-about",
            lucide_gpui::icon!(info),
            t!("Settings.tabs.about"),
            SettingsTab::About,
            active,
        ))
}
