use super::super::overview::surface;
use super::*;
use crate::ui::components::markdown::{Document, render_document};
#[path = "maintenance.rs"]
pub(super) mod maintenance;
#[path = "task_map.rs"]
pub(super) mod task_map;

fn sub(name: &str) -> SharedString {
    label(&format!("PreviewGallery.fixture_{name}"))
}

fn detail(c: &ThemeColors, title: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    h_stack()
        .min_w(px(0.))
        .min_h(px(54.))
        .px(px(14.))
        .py(px(9.))
        .gap(px(12.))
        .items_center()
        .border_b_1()
        .border_color(c.border)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(14.))
                .child(title.into()),
        )
        .child(
            div()
                .max_w(relative(0.62))
                .text_size(px(13.))
                .line_height(px(17.))
                .text_color(c.text_secondary)
                .child(value.into()),
        )
}

fn status(
    c: &ThemeColors,
    glyph: &'static str,
    title: SharedString,
    desc: SharedString,
    color: Hsla,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .px(px(14.))
        .py(px(12.))
        .gap(px(12.))
        .items_center()
        .rounded(px(10.))
        .bg(c.surface)
        .child(themed_icon(glyph, 21., color))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(c.text_secondary)
                        .child(desc),
                ),
        )
}

fn progress(c: &ThemeColors, percent: u8) -> Div {
    v_stack()
        .gap(px(7.))
        .child(
            h_stack()
                .w_full()
                .justify_between()
                .text_size(px(13.))
                .child(sub("progress"))
                .child(format!("{percent}%")),
        )
        .child(
            div()
                .h(px(8.))
                .rounded_full()
                .overflow_hidden()
                .bg(c.progress_track)
                .child(
                    div()
                        .size_full()
                        .w(relative(f32::from(percent) / 100.))
                        .rounded_full()
                        .bg(c.progress_fill),
                ),
        )
}

pub(super) fn primary(c: &ThemeColors, choice: Dialog, step: usize) -> AnyElement {
    let action = match choice.scene {
        0 if step == 0 => "read",
        0 => "finish",
        3 if step == 0 => "continue",
        3 => "finish",
        6 => "retry",
        24 => "advance",
        32..=35 => "next",
        38 => "refresh",
        47..=48 | 50 => "refresh",
        _ => return div().into_any_element(),
    };
    command(c, "preview-fixture-primary", true)
        .child(sub(action))
        .on_click(move |event, _, cx| {
            if !event.standard_click() {
                return;
            }
            match choice.scene {
                0 if step > 0 => close(cx),
                3 if step > 0 => open(Dialog { scene: 5, ..choice }, 0, cx),
                6 => open(Dialog { scene: 3, ..choice }, 0, cx),
                47 => open(
                    Dialog {
                        scene: 48,
                        ..choice
                    },
                    0,
                    cx,
                ),
                48 | 50 => open(
                    Dialog {
                        scene: 47,
                        ..choice
                    },
                    0,
                    cx,
                ),
                _ => open(choice, (step + 1) % 4, cx),
            }
        })
        .into_any_element()
}

pub(super) fn body(
    c: &ThemeColors,
    choice: Dialog,
    step: usize,
    agreement: &Document,
) -> AnyElement {
    let scene = choice.scene;
    let title = label(SCENARIOS[scene].key);
    let description = label(SCENARIOS[scene].detail);
    let rows =
        match scene {
            0..=1 => {
                return v_stack()
                    .gap(px(12.))
                    .child(status(
                        c,
                        SCENARIOS[scene].icon,
                        title,
                        description,
                        c.accent_text,
                    ))
                    .child(render_document(agreement, c, choice.dark))
                    .into_any_element();
            }
            3 => return login(c, title, description, step),
            6 => {
                return status(
                    c,
                    lucide_gpui::icon!(circle_alert),
                    title,
                    sub("expired"),
                    c.danger,
                )
                .into_any_element();
            }
            9 => vec![
                ("Portable", "BMCBL / data"),
                ("Profile", "AppData / BMCBL"),
                ("Instances", "Unchanged"),
            ],
            10..=15 => return project(c, choice, title, description),
            17 => vec![
                ("Filter", "CurseForge  /  Maps"),
                ("1", "Woodland demo"),
                ("2", "Sky islands demo"),
                ("Page", "1  2  3  …  5"),
            ],
            24 => {
                return v_stack()
                    .gap(px(12.))
                    .child(status(
                        c,
                        SCENARIOS[scene].icon,
                        title,
                        description,
                        c.accent_text,
                    ))
                    .child(
                        div()
                            .p(px(24.))
                            .w_full()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(c.border)
                            .text_size(px(13.))
                            .text_color(c.text_secondary)
                            .child(if step % 2 == 0 {
                                "DemoWorld.mcworld  ·  ZIP"
                            } else {
                                "DemoWorld.mcworld  ·  Demo conflict"
                            }),
                    )
                    .into_any_element();
            }
            28 => return task_map::delete_confirmation(c),
            29 => vec![
                ("Woodland", "2.1 MB · Survival"),
                ("Sky Islands", "7.4 MB · Creative"),
            ],
            30 => return task_map::world_picker(c, choice),
            31 => return map(c, task_map::world_title(step).unwrap_or(title), description, "XYZ  64 · 72 · -16"),
            32 => vec![
                ("LevelName", "Woodland · Demo"),
                (
                    "GameType",
                    if step % 2 == 0 {
                        "Survival"
                    } else {
                        "Creative"
                    },
                ),
                ("Difficulty", "Normal"),
                ("level.dat", "{\"GameType\":0,\"Difficulty\":2}"),
            ],
            33 => return map(c, title, description, "demo-model.obj  ·  128 × 64"),
            34 => return map(c, title, description, "demo-pixel.png  ·  32 × 32"),
            35 => return map(c, title, description, "demo-map.png  ·  128 × 128"),
            36 => return task_map::slime(c, choice, step),
            37 => return maintenance::form(c, choice, step),
            38 => return maintenance::update_example(c),
            39 => return maintenance::network(c, step),
            40 | 41 => return maintenance::report(c, scene == 40),
            43 => vec![
                ("Concurrent workers", "8"),
                ("Download mirrors", "Automatic"),
                ("Proxy", "Follow system"),
                ("Credentials", "Not collected by this preview"),
            ],
            44 => vec![
                ("Update", "Demo release ready"),
                ("Backup", "Demo export complete"),
                ("Tour", "Launch and install"),
            ],
            _ => Vec::new(),
        };
    v_stack()
        .w_full()
        .gap(px(10.))
        .child(status(
            c,
            SCENARIOS[scene].icon,
            title,
            description,
            c.accent_text,
        ))
        .child(surface(c).children(rows.into_iter().map(|(name, value)| detail(c, name, value))))
        .into_any_element()
}

fn login(c: &ThemeColors, title: SharedString, desc: SharedString, step: usize) -> AnyElement {
    v_stack()
        .gap(px(12.))
        .child(status(
            c,
            lucide_gpui::icon!(user_round),
            title,
            desc,
            c.accent_text,
        ))
        .child(if step == 0 {
            surface(c)
                .child(detail(c, "Device code · Demo", "DEMO-0000"))
                .child(detail(c, "Verification", "https://example.invalid/device"))
                .into_any_element()
        } else {
            progress(c, 62).into_any_element()
        })
        .into_any_element()
}

fn project(c: &ThemeColors, choice: Dialog, title: SharedString, desc: SharedString) -> AnyElement {
    let id = choice.scene;
    let subtitle = match id {
        10 => "CurseForge  ·  Woodland demo",
        11 => "LeviLamina  ·  Demo mod",
        12 => "Native  ·  Demo release",
        13 => "BMCBL  ·  Demo plugin",
        14 => "Demo plugin  ·  2.1.0 → 2.3.0",
        _ => "Demo plugin  ·  Requires BMCBL 0.3.0",
    };
    v_stack()
        .gap(px(12.))
        .child(status(
            c,
            SCENARIOS[id].icon,
            title,
            subtitle.into(),
            if id == 15 { c.danger } else { c.accent_text },
        ))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(c.text_secondary)
                .child(desc),
        )
        .child(
            surface(c)
                .child(detail(c, "README", "Demo description"))
                .child(detail(c, "Release files", "Demo package  ·  Windows x64"))
                .child(detail(
                    c,
                    if id == 11 {
                        "Dependencies"
                    } else {
                        "Compatibility"
                    },
                    if id == 11 {
                        "LeviLamina  ·  Lip"
                    } else {
                        "Minecraft Bedrock 1.21.130"
                    },
                )),
        )
        .into_any_element()
}

fn map(
    c: &ThemeColors,
    title: SharedString,
    desc: SharedString,
    caption: &'static str,
) -> AnyElement {
    v_stack()
        .gap(px(11.))
        .child(status(
            c,
            lucide_gpui::icon!(map),
            title,
            desc,
            c.accent_text,
        ))
        .child(
            v_stack()
                .w_full()
                .overflow_hidden()
                .rounded(px(9.))
                .children((0..6).map(|y| {
                    h_stack()
                        .h(px(18.))
                        .w_full()
                        .children((0..12).map(move |x| {
                            let ink = match (x + (y * 3)) % 7 {
                                0 => rgb(0x699cbb),
                                1 | 2 => rgb(0x9bb874),
                                3 => rgb(0xbbab71),
                                _ => rgb(0x798d58),
                            };
                            div().flex_1().h_full().bg(ink)
                        }))
                })),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(c.text_secondary)
                .child(caption),
        )
        .into_any_element()
}
