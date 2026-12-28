use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::SettingsPageState;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::common::{snapshot_from_state, spawn_persist_settings};
use crate::config::settings::{ChromeBlur, GlassMaterial};
use crate::ui::components::{
    button::{command, ghost_button},
    dropdown::{Dropdown, DropdownOption},
    icon::themed_icon,
    slider::Slider,
    tabs::{TabItem, Tabs},
    toggle_switch::ToggleSwitch,
};
use crate::ui::state::theme::ThemeState;

mod background;
mod font;
#[cfg(target_os = "linux")]
mod gnome_buttons;
mod theme_color;

pub(super) use background::render_background_dialog;
pub(super) use theme_color::render_theme_color_popup;

const MATERIAL_DETAILS: &str = "appearance-material-details";

pub(super) fn render_customization_tab(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    system_font_names: &[String],
    mode: &str,
) -> Div {
    let page = super::overview::group_stack()
        .max_w(px(880.))
        .child(crate::ui::interface::Selector)
        .child(ThemeSamples {
            colors: *colors,
            mode: mode.to_owned(),
        })
        .child(display_section(colors, state, mode))
        .child(type_and_motion_section(
            colors,
            i18n,
            state,
            system_font_names,
        ));
    #[cfg(target_os = "linux")]
    let page = page.when(gnome_buttons::available(), |p| {
        p.child(desktop_buttons(colors))
    });
    v_stack().w_full().min_w(px(0.)).items_center().child(page)
}

#[cfg(target_os = "linux")]
fn desktop_buttons(c: &ThemeColors) -> Div {
    use crate::ui::components::toast::{self, ToastKind};
    appearance_section(
        c,
        t!("CustomizationSettings.gnome_title"),
        appearance_row(c, true)
            .child(super::common::card_text(
                c,
                t!("CustomizationSettings.gnome_buttons"),
                t!("CustomizationSettings.gnome_scope"),
            ))
            .child(
                command(&c.system_actions(), "appearance-gnome-buttons", false)
                    .child(t!("CustomizationSettings.gnome_apply"))
                    .on_click(|ev, _, cx| {
                        if !ev.standard_click() {
                            return;
                        }
                        cx.spawn(async move |cx| {
                            let ok = matches!(
                                crate::tasks::runtime::blocking::run_io(gnome_buttons::apply).await,
                                Ok(Ok(()))
                            );
                            let (kind, msg) = if ok {
                                (ToastKind::Success, t!("CustomizationSettings.gnome_done"))
                            } else {
                                (ToastKind::Error, t!("CustomizationSettings.gnome_failed"))
                            };
                            toast::async_app::push(cx, kind, msg);
                        })
                        .detach();
                    }),
            ),
    )
}

#[derive(IntoElement)]
struct ThemeSamples {
    colors: ThemeColors,
    mode: String,
}

impl RenderOnce for ThemeSamples {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use crate::config::settings::{THEME_MODE_DARK, THEME_MODE_LIGHT};
        let compact = window.viewport_size().width <= px(760.);
        h_stack()
            .w_full()
            .min_w(px(0.))
            .gap(px(if compact { 8. } else { 20. }))
            .children(
                [
                    (THEME_MODE_LIGHT, false, t!("Settings.light")),
                    (THEME_MODE_DARK, true, t!("Settings.dark")),
                ]
                .into_iter()
                .map(|(mode, dark, title)| {
                    let c = &self.colors;
                    let actions = c.system_actions();
                    let chosen = self.mode == mode;
                    let tint =
                        c.bg.blend(actions.accent.alpha(if c.bg.l < 0.5 { 0.18 } else { 0.11 }));
                    v_stack()
                        .id(("theme-sample", usize::from(dark)))
                        .flex_1()
                        .min_w(px(0.))
                        .rounded(px(18.))
                        .border_1()
                        .border_color(transparent_black())
                        .bg(if chosen { tint } else { c.bg })
                        .cursor_pointer()
                        .tab_index(0)
                        // Keep a 1 px focus border without adding to the HTML sample's 9 px inset.
                        .p(px(8.))
                        .gap(px(8.))
                        .items_center()
                        .when(!chosen, |sample| sample.hover(|s| s.bg(c.surface_hover)))
                        .active(|s| s.opacity(0.88))
                        .focus_visible(|s| s.border_color(actions.accent_text))
                        .child(
                            div()
                                .w_full()
                                .h(px(if compact { 95. } else { 145. }))
                                .rounded(px(13.))
                                .overflow_hidden()
                                .child(
                                    crate::ui::interface::appearance_sample(cx, dark)
                                        .size_full()
                                        .object_fit(ObjectFit::Cover),
                                ),
                        )
                        .child(
                            h_stack()
                                .h(px(21.))
                                .gap(px(6.))
                                .items_center()
                                .text_color(if chosen {
                                    actions.accent_text
                                } else {
                                    c.text_primary
                                })
                                .child(title)
                                .when(chosen, |label| {
                                    label.child(themed_icon(
                                        lucide_gpui::icon!(circle_check),
                                        17.,
                                        actions.accent_text,
                                    ))
                                }),
                        )
                        .on_click(move |_, _, cx| ThemeState::set_mode_global(mode, cx))
                }),
            )
    }
}

fn appearance_section(c: &ThemeColors, title: SharedString, content: Div) -> Div {
    super::overview::group(title, super::overview::surface(c).child(content))
}

fn appearance_row(c: &ThemeColors, first: bool) -> Div {
    super::rows::form_row_with_divider(c, !first).flex_wrap()
}

fn details_trigger(
    c: &ThemeColors,
    id: &'static str,
    open: bool,
    label: SharedString,
) -> Stateful<Div> {
    let actions = c.system_actions();
    ghost_button(&actions, id, label)
        .text_color(actions.accent_text)
        .child(themed_icon(
            if open {
                lucide_gpui::icon!(chevron_up)
            } else {
                lucide_gpui::icon!(chevron_down)
            },
            15.,
            actions.accent_text,
        ))
        .on_click(move |_, _, cx| {
            cx.update_global(|s: &mut SettingsPageState, _| {
                if !s.expanded.remove(id) {
                    s.expanded.insert(id);
                }
            });
        })
}

fn display_section(c: &ThemeColors, state: &SettingsPageState, mode: &str) -> Div {
    use crate::config::settings::{THEME_MODE_DARK, THEME_MODE_LIGHT, THEME_MODE_SYSTEM};
    let theme_choices = [
        (THEME_MODE_LIGHT, t!("Settings.light")),
        (THEME_MODE_DARK, t!("Settings.dark")),
        (THEME_MODE_SYSTEM, t!("TopNav.theme_auto")),
    ]
    .into_iter()
    .map(|(id, label)| {
        TabItem::new(id, label, mode == id, move |_, cx| {
            ThemeState::set_mode_global(id, cx)
        })
    })
    .collect();
    let system = c.system_actions();
    let segment = ThemeColors {
        paper: c.surface,
        accent_wash: c.paper,
        ..system
    };
    let material_open = state.expanded.contains(MATERIAL_DETAILS);
    appearance_section(
        c,
        t!("CustomizationSettings.display"),
        v_stack()
            .child(
                appearance_row(c, true).child(t!("Settings.mode")).child(
                    Tabs::new("settings-theme-segment", &segment, theme_choices)
                        .height(px(38.))
                        .embedded(),
                ),
            )
            .child(
                appearance_row(c, false)
                    .child(t!("CustomizationSettings.accent"))
                    .child(theme_color::accent_control(c, state).relative().child(
                        crate::ui::onboarding::targets::observe(
                            crate::ui::onboarding::targets::Target::AppearancePalette,
                        ),
                    )),
            )
            .child(
                appearance_row(c, false)
                    .child(t!("CustomizationSettings.home_cover"))
                    .child(
                        ghost_button(
                            &system,
                            "appearance-home-cover-open",
                            t!("TopNav.icon_select"),
                        )
                        .text_color(system.accent_text)
                        .child(themed_icon(
                            lucide_gpui::icon!(chevron_right),
                            13.,
                            system.accent_text,
                        ))
                        .on_click(|event, _, cx| {
                            if !event.standard_click() {
                                return;
                            }
                            let path = cx
                                .global::<crate::ui::views::manage::state::ManagePageState>()
                                .selected()
                                .map(|entry| entry.path.clone());
                            if let Some(path) = path {
                                crate::ui::main_window::show_instance_cover_for(path, cx);
                            } else {
                                crate::ui::components::toast::push(
                                    cx,
                                    t!("CustomizationSettings.home_cover_requires_instance"),
                                );
                            }
                        }),
                    ),
            )
            .child(
                appearance_row(c, false)
                    .child(t!("CustomizationSettings.custom_background"))
                    .child(
                        ghost_button(
                            &system,
                            "appearance-background-open",
                            t!("CustomizationSettings.local_network"),
                        )
                        .text_color(system.accent_text)
                        .child(themed_icon(
                            lucide_gpui::icon!(chevron_right),
                            13.,
                            system.accent_text,
                        ))
                        .on_click(|event, _, cx| {
                            if event.standard_click() {
                                cx.update_global(|settings: &mut SettingsPageState, _| {
                                    settings.background_dialog_open = true;
                                });
                            }
                        }),
                    ),
            )
            .child(
                appearance_row(c, false)
                    .child(t!("ChromeMaterial.title"))
                    .child(details_trigger(
                        c,
                        MATERIAL_DETAILS,
                        material_open,
                        chrome_material_label(state.glass_material),
                    )),
            )
            .when(material_open, |section| {
                section
                    .child(chrome_material_row(c, state))
                    .when(state.glass_material != GlassMaterial::Off, |g| {
                        g.child(chrome_blur_row(c, state))
                    })
            }),
    )
}

fn type_and_motion_section(
    c: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    names: &[String],
) -> Div {
    appearance_section(
        c,
        t!("Settings.typography"),
        v_stack()
            .child(font::render_font_card(c, i18n, state, names))
            .child(
                appearance_row(c, false)
                    .child(t!("CustomizationSettings.cold_start"))
                    .child(ToggleSwitch::new(
                        "settings-launch-anim-toggle",
                        c,
                        state.show_launch_animation,
                        |cx| {
                            let snapshot = cx.update_global(|s: &mut SettingsPageState, _| {
                                s.show_launch_animation = !s.show_launch_animation;
                                snapshot_from_state(s)
                            });
                            spawn_persist_settings(snapshot, None, cx);
                        },
                    )),
            )
            .child(
                appearance_row(c, false)
                    .child(t!("CustomizationSettings.startup_preview"))
                    .child(
                        command(c, "appearance-replay-startup", false)
                            .child(themed_icon(
                                lucide_gpui::icon!(rotate_ccw),
                                15.,
                                c.text_secondary,
                            ))
                            .child(t!("CustomizationSettings.replay"))
                            .on_click(|_, _, cx| {
                                crate::ui::main_window::replay_startup_preview(cx)
                            }),
                    ),
            ),
    )
}

fn chrome_material_label(mode: GlassMaterial) -> SharedString {
    match mode {
        GlassMaterial::Blur => t!("ChromeMaterial.blur"),
        GlassMaterial::Off => t!("ChromeMaterial.off"),
    }
}

fn chrome_material_row(colors: &ThemeColors, state: &SettingsPageState) -> Div {
    let variants = [GlassMaterial::Blur, GlassMaterial::Off];
    let selected = variants
        .iter()
        .position(|&mode| mode == state.glass_material)
        .unwrap_or(0);
    let options = vec![
        DropdownOption::from(t!("ChromeMaterial.blur")),
        DropdownOption::from(t!("ChromeMaterial.off")),
    ];
    appearance_row(colors, false)
        .child(t!("CustomizationSettings.material_mode"))
        .child(
            Dropdown::new(
                "settings-chrome-material",
                colors,
                px(142.),
                options[selected].label.clone(),
                options,
                selected,
                true,
                move |index, _, cx| {
                    let Some(mode) = variants.get(index).copied() else {
                        return;
                    };
                    if cx.global::<SettingsPageState>().glass_material == mode {
                        return;
                    }
                    cx.update_global(|state: &mut SettingsPageState, _| {
                        state.glass_material = mode
                    });
                    super::common::persist_chrome_material(mode, cx);
                },
            )
            .with_height(px(32.)),
        )
}

fn chrome_blur_row(colors: &ThemeColors, state: &SettingsPageState) -> Div {
    let mode = state.glass_material;
    let value = state.chrome_blur_preview.for_material(mode);
    let id = match mode {
        GlassMaterial::Blur => "settings-standard-blur",
        GlassMaterial::Off => unreachable!("off does not display a blur slider"),
    };
    let to_px = |next: f32| next.round().clamp(0., f32::from(ChromeBlur::MAX_PX)) as u8;
    appearance_row(colors, false)
        .child(t!("ChromeMaterial.blur_strength"))
        .child(
            h_stack()
                .items_center()
                .gap(px(10.))
                .child(
                    Slider::new(
                        id,
                        colors,
                        0.,
                        f32::from(ChromeBlur::MAX_PX),
                        f32::from(value),
                        move |next, cx| {
                            let next = to_px(next);
                            let state = cx.global::<SettingsPageState>();
                            if state.loaded
                                && state.glass_material == mode
                                && state.chrome_blur_preview.for_material(mode) != next
                            {
                                cx.update_global(|state: &mut SettingsPageState, _| {
                                    state.chrome_blur_preview.set(mode, next);
                                });
                            }
                        },
                    )
                    .on_commit(move |next, cx| {
                        let next = to_px(next);
                        let state = cx.global::<SettingsPageState>();
                        if !state.loaded || state.glass_material != mode {
                            return;
                        }
                        let changed = state.chrome_blur.for_material(mode) != next;
                        if changed || state.chrome_blur_preview.for_material(mode) != next {
                            cx.update_global(|state: &mut SettingsPageState, _| {
                                state.chrome_blur.set(mode, next);
                                state.chrome_blur_preview.set(mode, next);
                            });
                        }
                        if changed {
                            super::common::persist_chrome_material(mode, cx);
                        }
                    })
                    .width(px(148.)),
                )
                .child(
                    div()
                        .w(px(64.))
                        .flex_none()
                        .text_right()
                        .text_color(colors.text_secondary)
                        .font_weight(FontWeight::NORMAL)
                        .child(format!("{value} px")),
                ),
        )
}
