//! Offline gallery specimens: actions change only the gallery draft or show
//! a preview notice. Never call production installers, filesystem or probes.
use super::*;
use crate::ui::components::{
    button::{ghost_button, secondary_button},
    dropdown::{Dropdown, DropdownOption},
    input::{Input, InputState},
    toast,
    toggle_switch::ToggleSwitch,
};

const ICONS: [&str; 24] = [
    "Release",
    "Preview",
    "EducationEdition",
    "EducationEditionPreview",
    "tnt",
    "pig",
    "creeper",
    "slime",
    "player",
    "fox",
    "panda",
    "wolf",
    "cat",
    "cow",
    "sheep",
    "chicken",
    "bee",
    "allay",
    "axolotl",
    "frog",
    "parrot",
    "ender_pearl",
    "enderman",
    "warden",
];

pub(super) fn handles(scene: usize) -> bool {
    matches!(scene, 18..=20 | 22..=23 | 25)
}

pub(super) fn overlay(
    c: &ThemeColors,
    backdrop: Hsla,
    choice: Dialog,
    step: usize,
    viewport: Pixels,
) -> AnyElement {
    let placement = ScenarioShell::for_scene(choice.scene);
    let handle = modal::DismissHandle::new();
    let close_header = handle.clone();
    let system = c.system_actions();
    if matches!(choice.scene, 19 | 20) {
        let specimen = if choice.scene == 19 {
            GameInstallExample { colors: system, choice, step, handle: handle.clone() }.into_any_element()
        } else {
            ResourceInstallExample { colors: system, choice, step, handle: handle.clone() }.into_any_element()
        };
        return modal::dismissible_layer(specimen, backdrop, Rc::new(close), placement.options(handle));
    }
    if choice.scene == 22 {
        return modal::dismissible_layer(
            PluginInstallExample { colors: *c, handle: handle.clone(), update: step != 0 },
            backdrop, Rc::new(close), placement.options(handle),
        );
    }
    let (title, content) = match choice.scene {
        18 => (
            label(SCENARIOS[18].key),
            icons(&system, choice, step, viewport),
        ),
        23 => (
            label(if step == 0 {
                "PreviewGallery.sample_local_title"
            } else {
                "PreviewGallery.sample_remove_title"
            }),
            local(c, choice, step),
        ),
        25 => (
            label("PreviewGallery.sample_cdn_title"),
            cdn(c, choice, step),
        ),
        _ => unreachable!(),
    };
    let shell = placement
        .container(c)
        .child(dialog::title_bar(c, title, move |cx| {
            close_header.dismiss(cx)
        }))
        .child(
            div()
                .id(("preview-scenario-content", choice.scene))
                .min_h(px(0.))
                .flex_shrink()
                .px(px(24.))
                .pt(px(if choice.scene == 25 { 4. } else { 6. }))
                .pb(px(18.))
                .overflow_y_scrollbar()
                .child(content),
        )
        .children(footer(&system, choice, step, handle.clone()));
    modal::dismissible_layer(shell, backdrop, Rc::new(close), placement.options(handle))
}

fn notify(cx: &mut App) {
    toast::push(cx, t!("TopNav.preview_isolated"));
}

fn footer(
    c: &ThemeColors,
    choice: Dialog,
    step: usize,
    handle: modal::DismissHandle,
) -> Option<Div> {
    let dismiss = handle.clone();
    let cancel = secondary_button(c, "preview-install-cancel", t!("common.cancel"))
        .h(px(34.))
        .min_w(px(76.))
        .on_click(move |_, _, cx| dismiss.dismiss(cx));
    let confirm = |title: SharedString| {
        let dismiss = handle.clone();
        command(c, "preview-fixture-primary", true)
            .h(px(34.))
            .min_w(px(76.))
            .child(title)
            .on_click(move |_, _, cx| {
                dismiss.dismiss(cx);
                notify(cx);
            })
    };
    Some(match choice.scene {
        18 => dialog::actions(
            c,
            h_stack().flex_1().child(
                ghost_button(c, "preview-icon-reset", t!("TopNav.icon_default"))
                    .text_color(c.accent_text)
                    .on_click(move |_, _, cx| open(choice, 0, cx)),
            ),
            h_stack()
                .gap(px(9.))
                .child(cancel)
                .child(confirm(t!("TopNav.icon_done"))),
        ),
        23 if step == 0 => return None,
        23 => dialog::actions(c, cancel, confirm(t!("common.delete")).bg(c.danger)),
        25 => dialog::actions(
            c,
            div(),
            crate::ui::components::cdn_node::retest_button(
                c,
                "preview-fixture-primary",
                label("PreviewGallery.sample_retest"),
            )
            .on_click(move |_, _, cx| {
                open(choice, (step + 4) % 8, cx);
                notify(cx);
            }),
        ),
        _ => return None,
    })
}

fn text(c: &ThemeColors, value: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .line_height(px(18.))
        .text_color(c.text_secondary)
        .child(value.into())
}

fn lead(
    c: &ThemeColors,
    icon: impl IntoElement,
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .gap(px(14.))
        .py(px(4.))
        .child(icon)
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .child(text(c, subtitle).truncate()),
        )
}

fn field(c: &ThemeColors, name: SharedString, value: impl IntoElement, separated: bool) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(10.))
        .min_h(px(52.))
        .when(separated, |row| row.border_b_1().border_color(c.border))
        .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).child(name))
        .child(value)
}

#[derive(IntoElement)]
struct SampleName(&'static str, Pixels);

impl RenderOnce for SampleName {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let initial = self.0;
        let input = window.use_keyed_state(
            (
                "preview-game-install-name",
                usize::from(initial == "1.21.130"),
            ),
            cx,
            |window, cx| {
                let mut input = InputState::new(window, cx);
                input.set_text(initial, cx);
                input
            },
        );
        Input::new(&input).neutral_shell().w(self.1)
    }
}

#[derive(IntoElement)]
struct GameInstallExample {
    colors: ThemeColors,
    choice: Dialog,
    step: usize,
    handle: modal::DismissHandle,
}

impl RenderOnce for GameInstallExample {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use crate::ui::components::game_install as view;
        let Self { colors: c, choice, step, handle } = self;
        let has_data = cfg!(windows);
        let layout = view::Layout::new(window.viewport_size(), true, false, has_data);
        let scroll_state = window.use_keyed_state("preview-version-install-scroll", cx, |_, _| ScrollHandle::new());
        let scroll = scroll_state.read(cx).clone();
        let location = step & 1;
        let loader = ((step & 6) >> 1).min(2);
        let data_idx = (step >> 5) & 1;
        let expanded = step & 128 != 0;
        let (version, size) = if step & 16 == 0 { ("1.21.132", "1.24 GB") }
            else { ("1.21.130", "1.18 GB") };
        let summary = layout.summary(
            &c, "images/minecraft/Release.png", format!("Minecraft {version}").into(),
            format!("{} · GDK · {size}", t!("Catalog.channel_release")).into(),
        );
        let vertical = |label: SharedString, control: Dropdown| {
            v_stack().gap(px(6.)).min_w(px(0.))
                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(label))
                .child(control)
        };
        let fixture_picker = |id: &'static str, width: Pixels, options: Vec<SharedString>, index: usize, select: fn(usize, usize) -> usize| {
            Dropdown::new(id, &c, width, options[index].clone(),
                options.into_iter().map(DropdownOption::from).collect(), index, true,
                move |index, _, cx| open(choice, select(step, index), cx))
                .with_height(px(38.))
        };
        let install = vertical(t!("DownloadPage.install_location"), fixture_picker(
            "preview-install-location", layout.location_width,
            vec![label("PreviewGallery.sample_library"), "D:/Minecraft".into()],
            location, |step, index| (step & !1) | index,
        ));
        let data = has_data.then(|| vertical(t!("VersionSettingsModal.data_location"), fixture_picker(
            "preview-install-game-data", layout.location_width,
            vec![t!("VersionSettingsModal.data_instance"), t!("VersionSettingsModal.data_system")],
            data_idx, |step, index| (step & !32) | (index << 5),
        )));
        let path = div().text_size(px(12.)).text_color(c.text_secondary).truncate()
            .child(if location == 0 { "BMCBL / versions" } else { "D:/Minecraft" }).into_any_element();
        let nodes = [("香港", "18 ms"), ("东京", "45 ms"), ("新加坡", "62 ms")];
        let selected = ((step >> 8) & 3).min(nodes.len() - 1);
        let (host, speed) = nodes[selected];
        let reveal = scroll.clone();
        let body = v_stack().flex_none().gap(px(10.))
            .child(view::options(&c)
                .child(view::option_row(&c, t!("DownloadPage.install_instance_label"), SampleName(version, layout.control_width), true))
                .child(layout.form_locations(&c, install, path, data))
                .child(view::option_row(&c, t!("DownloadPage.install_loader_section"), fixture_picker(
                    "preview-install-loader", layout.control_width,
                    vec![t!("DownloadPage.install_vanilla_loader"), "LeviLamina 1.7.0".into(), "LeviLamina 1.6.2".into()],
                    loader, |step, index| (step & !6) | (index << 1),
                ), false))
                .child(view::option_row(&c, t!("GameSettings.keep_downloaded_game_package"),
                    ToggleSwitch::new("preview-keep-package", &c, step & 8 == 0,
                        move |cx| open(choice, step ^ 8, cx)), false)))
            .child(v_stack().gap(px(6.))
                .child(h_stack().items_center().gap(px(10.)).min_w(px(0.))
                    .child(view::cdn_disclosure(&c, "preview-install-cdn-expand", expanded)
                        .on_click(move |event, _, cx| {
                            if event.standard_click() {
                                view::reveal_nodes(&reveal, !expanded);
                                open(choice, step ^ 128, cx);
                            }
                        }))
                    .child(div().flex_1().min_w(px(0.)).truncate().text_right().text_size(px(12.))
                        .text_color(c.text_secondary).child(format!("{host} · {speed}")))
                    .when(expanded, |bar| bar.child(
                        ghost_button(&c, "preview-install-cdn-retest", t!("DownloadPage.cdn_retest"))
                            .h(px(30.)).on_click(|_, _, cx| notify(cx)))))
                .when(expanded, |panel| {
                    let rows = nodes.into_iter().enumerate().map(|(i, (name, ms))| {
                        crate::ui::components::cdn_node::row(
                            &c, ("preview-inline-cdn", i), name.into(), Some(ms.into()), i > 0, selected == i, true,
                        ).on_click(move |_, _, cx| open(choice, (step & !768) | (i << 8), cx))
                    });
                    panel.child(view::node_list(view::options(&c).flex_none().overflow_hidden().children(rows)))
                }));
        let footer = view::footer().children(
            [(false, "preview-install-download-only", t!("TopNav.download_only")),
                (true, "preview-install-confirm", t!("DownloadPage.start_install"))].into_iter()
                .map(|(primary, id, label)| {
                    let dismiss = handle.clone();
                    view::action(&c, id, label, primary).on_click(move |_, _, cx| {
                        dismiss.dismiss(cx);
                        notify(cx);
                    })
                }),
        );
        layout.shell(&c, true, t!("TopNav.install_game_version"), "".into(),
            Some(summary), body, footer, &scroll, move |cx| handle.dismiss(cx))
    }
}

fn resource_compatible(release: usize, target: usize) -> bool {
    release == 0 || (release == 1 && target == 1)
}

const RESOURCE_VERSIONS: [&str; 3] = ["2.4.0", "1.2.0", "1.0.0"];
#[derive(IntoElement)]
struct ResourceInstallExample {
    colors: ThemeColors,
    choice: Dialog,
    step: usize,
    handle: modal::DismissHandle,
}

impl RenderOnce for ResourceInstallExample {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        use crate::ui::components::resource_install as ui;
        let Self {
            colors: c,
            choice,
            step,
            handle,
        } = self;
        let layout = ui::Layout::new(window.viewport_size());
        let release = step % 3;
        let dates = ["2026/12/12", "2026/07/18", "2026/04/21"];
        let sizes = ["6.4 MB", "5.9 MB", "5.4 MB"];
        let builds = [
            "1.21.132 / 1.21.130 / 1.21.120",
            "1.21.120 / 1.21.100",
            "1.21.90 / 1.20.80",
        ];
        let metadata =
            |i: usize| SharedString::from(format!("MCPACK · {} · {}", sizes[i], dates[i]));
        let summary = ui::summary(
            &c,
            ui::placeholder(&c),
            "Naturalist".into(),
            Some(metadata(release)),
        );
        let versions = RESOURCE_VERSIONS.map(|version| SharedString::from(format!("v{version}")));
        let file = Dropdown::new(
            "preview-resource-version",
            &c,
            layout.field_width,
            versions[release].clone(),
            versions
                .into_iter()
                .enumerate()
                .map(|(i, label)| DropdownOption {
                    label,
                    detail: Some(metadata(i)),
                })
                .collect(),
            release,
            true,
            move |index, _, cx| open(choice, (step / 3) * 3 + index, cx),
        )
        .with_height(px(36.))
        .align_menu_end();

        // The fixture mirrors production: only compatible destinations are offered,
        // while an incompatible file remains available through Download Only.
        let names = ["Minecraft 1.21.132", "Minecraft 1.21.120"];
        let targets: Vec<_> = (0..names.len())
            .filter(|&i| resource_compatible(release, i))
            .collect();
        let target = targets
            .iter()
            .copied()
            .find(|&i| i == (step / 3) % 2)
            .or_else(|| targets.first().copied());
        let destination = target.map(|index| {
            let label = SharedString::from(names[index]);
            let picker = if targets.len() == 1 {
                ui::value("preview-resource-instance-label", label)
            } else {
                Dropdown::new(
                    "preview-resource-target",
                    &c,
                    layout.field_width,
                    label,
                    targets
                        .iter()
                        .map(|&i| DropdownOption::from(names[i]))
                        .collect(),
                    targets.iter().position(|&i| i == index).unwrap_or_default(),
                    true,
                    move |i, _, cx| open(choice, targets[i] * 3 + release, cx),
                )
                .with_height(px(36.))
                .align_menu_end()
                .into_any_element()
            };
            (
                picker,
                format!("BMCBL/instances/{}/games/com.mojang", names[index]).into(),
            )
        });
        let body = layout.options(
            &c,
            file,
            destination,
            crate::ui::views::download::curseforge::VersionDisclosure::from_versions(
                ("preview-resource-compatible", release),
                &c,
                builds[release].split(" / "),
                2,
            ),
        );
        let safe = |id, label: SharedString, primary: bool, enabled: bool| {
            let dismiss = handle.clone();
            ui::action(&c, id, label, primary, enabled).when(enabled, |button| {
                button.on_click(move |_, _, cx| {
                    dismiss.dismiss(cx);
                    notify(cx);
                })
            })
        };
        let cancel = handle.clone();
        layout.shell(
            &c,
            summary,
            body,
            safe(
                "preview-resource-download-only",
                t!("TopNav.download_only"),
                false,
                true,
            ),
            safe(
                "preview-resource-install",
                t!("CurseForgeInstall.download_and_install"),
                true,
                target.is_some(),
            ),
            move |cx| cancel.dismiss(cx),
        )
    }
}

#[derive(IntoElement)]
struct PluginInstallExample {
    colors: ThemeColors,
    handle: modal::DismissHandle,
    update: bool,
}

impl RenderOnce for PluginInstallExample {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        use crate::ui::components::{plugin_icon, plugin_install as ui};
        let c = &self.colors;
        let actions = c.system_actions();
        let header = ui::Header {
            title: if self.update { t!("PluginSettings.review_update") } else { t!("PluginSettings.review_install") },
            icon: plugin_icon::render(c, px(42.), None),
            name: if self.update { "CheckNat" } else { "WorldPort" }.into(),
            metadata: if self.update { "Community Lab · v1.1.0 → v1.2.0".into() } else { label("PreviewGallery.sample_plugin_meta") },
        };
        let rows = ui::permissions(c, t!("PluginSettings.review_required"), label("PreviewGallery.sample_plugin_footnote"))
            .child(ui::permission_row(c, if self.update { lucide_gpui::icon!(network) } else { lucide_gpui::icon!(folder_open) },
                if self.update { t!("PluginSettings.project_network") } else { label("PreviewGallery.sample_save_access") },
                ui::notice(c, label(if self.update { "PluginSettings.market_network_example" } else { "PreviewGallery.sample_save_access_detail" }))))
            .child(ui::permission_row(c, lucide_gpui::icon!(hard_drive),
                label("PreviewGallery.sample_plugin_directory"),
                ui::notice(c, label("PreviewGallery.sample_plugin_directory_detail"))));
        let close = self.handle.clone();
        let cancel = self.handle.clone();
        let install = self.handle;
        ui::shell(c, window.viewport_size(), header, rows,
            secondary_button(&actions, "preview-plugin-cancel", t!("common.cancel"))
                .h(px(34.)).min_w(px(76.)).on_click(move |_, _, cx| cancel.dismiss(cx)),
            command(&actions, "preview-plugin-install", true).child(if self.update { t!("DownloadPage.plugins_update") } else { t!("common.install") })
                .h(px(34.)).min_w(px(76.)).on_click(move |event, _, cx| {
                    if event.standard_click() {
                        install.dismiss(cx);
                        notify(cx);
                    }
                }),
            move |cx| close.dismiss(cx))
    }
}

fn action_row(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    glyph: &'static str,
    name: SharedString,
    ink: Hsla,
    selected: bool,
    action: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    ghost_button(c, id, "")
        .w_full()
        .h(px(41.))
        .px(px(11.))
        .gap(px(12.))
        .justify_start()
        .text_color(ink)
        .child(themed_icon(glyph, 18., ink))
        .child(div().flex_1().text_size(px(14.)).child(name))
        .when(selected, |row| {
            row.child(themed_icon(lucide_gpui::icon!(check), 16., c.accent_text))
        })
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                action(cx);
            }
        })
}

fn local(c: &ThemeColors, choice: Dialog, step: usize) -> Div {
    if step != 0 {
        return text(c, label("PreviewGallery.sample_remove_note"));
    }
    v_stack()
        .w_full()
        .gap(px(2.))
        .child(action_row(
            c,
            "preview-local-install",
            lucide_gpui::icon!(archive),
            label("PreviewGallery.sample_direct_install"),
            c.text_primary,
            false,
            move |cx| {
                open(
                    Dialog {
                        scene: 19,
                        ..choice
                    },
                    16,
                    cx,
                )
            },
        ))
        .child(action_row(
            c,
            "preview-local-download",
            lucide_gpui::icon!(refresh_cw),
            label("PreviewGallery.sample_redownload"),
            c.text_primary,
            false,
            |cx| {
                close(cx);
                notify(cx);
            },
        ))
        .child(action_row(
            c,
            "preview-local-remove",
            lucide_gpui::icon!(trash_2),
            label("PreviewGallery.sample_remove_package"),
            c.danger,
            false,
            move |cx| open(choice, 1, cx),
        ))
}

fn cdn(c: &ThemeColors, choice: Dialog, step: usize) -> Div {
    let alternate = step >= 4;
    let labels = [
        label("PreviewGallery.sample_auto"),
        format!(
            "{} · {} ms",
            label("PreviewGallery.sample_hong_kong"),
            if alternate { 19 } else { 18 }
        )
        .into(),
        format!(
            "{} · {} ms",
            label("PreviewGallery.sample_tokyo"),
            if alternate { 46 } else { 45 }
        )
        .into(),
        format!(
            "{} · {} ms",
            label("PreviewGallery.sample_singapore"),
            if alternate { 60 } else { 62 }
        )
        .into(),
    ];
    v_stack()
        .w_full()
        .children(labels.into_iter().enumerate().map(|(index, name)| {
            crate::ui::components::cdn_node::row(
                c, ("preview-node", index), name, None, index != 0, step % 4 == index, true,
            )
            .on_click(move |_, _, cx| open(choice, (step & 4) | index, cx))
        }))
}

fn icon(index: usize, size: Pixels) -> Img {
    let dir = if index < 4 { "minecraft" } else { "map/entity" };
    img(SharedString::from(format!(
        "images/{dir}/{}.png",
        ICONS[index]
    )))
    .size(size)
    .flex_none()
    .rounded(px(8.))
    .object_fit(ObjectFit::Contain)
}

fn icons(c: &ThemeColors, choice: Dialog, step: usize, viewport: Pixels) -> Div {
    let active = step % ICONS.len();
    let narrow = viewport <= px(440.);
    let (columns, gap) = if narrow { (6, px(5.)) } else { (8, px(8.)) };
    let width = (viewport * 0.94).min(px(472.)) - px(48.);
    let cell = ((width - gap * (columns - 1) as f32) / columns as f32).max(px(0.));
    let mut grid = v_stack().w_full().gap(gap);
    for (line, chunk) in ICONS.chunks(columns).enumerate() {
        grid = grid.child(h_stack().gap(gap).children(chunk.iter().enumerate().map(
            |(column, _)| {
                let i = line * columns + column;
                command(c, ("preview-icon-tile", i), false)
                    .size(cell)
                    .p(px(0.))
                    .justify_center()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(if active == i {
                        c.accent
                    } else {
                        transparent_black()
                    })
                    .bg(if active == i {
                        c.accent_wash
                    } else {
                        transparent_black()
                    })
                    .child(icon(i, (cell - px(12.)).max(px(0.))))
                    .on_click(move |_, _, cx| open(choice, i, cx))
            },
        )));
    }
    v_stack()
        .w_full()
        .child(
            h_stack()
                .w_full()
                .min_w(px(0.))
                .items_center()
                .gap(px(if narrow { 14. } else { 22. }))
                .pt(px(4.))
                .pb(px(17.))
                .border_b_1()
                .border_color(c.border)
                .child(icon(active, px(if narrow { 56. } else { 79. })))
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .items_start()
                        .gap(px(5.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Minecraft 1.21.132"),
                        )
                        .child(text(
                            c,
                            label(&format!("TopNav.icon_preset.{}", ICONS[active])),
                        ))
                        .child(
                            secondary_button(
                                c,
                                "preview-icon-local",
                                t!("TopNav.icon_local_image"),
                            )
                            .h(px(32.))
                            .mt(px(5.))
                            .on_click(|_, _, cx| notify(cx)),
                        ),
                ),
        )
        .child(
            h_stack()
                .w_full()
                .items_center()
                .justify_between()
                .pt(px(17.))
                .pb(px(12.))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t!("TopNav.icon_builtin")),
                )
                .child(text(c, t!("TopNav.icon_count", count = ICONS.len()))),
        )
        .child(grid)
        .child(
            text(c, t!("TopNav.icon_drop"))
                .mt(px(14.))
                .text_size(px(12.)),
        )
}
