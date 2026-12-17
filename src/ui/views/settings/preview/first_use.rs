use super::*;
use crate::ui::components::toggle_switch::ToggleSwitch;
use std::rc::Rc;

fn first_label(zh: &'static str, en: &'static str) -> SharedString {
    use crate::i18n::Locale;
    match crate::ui::state::i18n::global_i18n().locale() {
        Locale::ZhCn | Locale::ZhTw => zh.into(),
        _ => en.into(),
    }
}

fn text(key: &str) -> SharedString {
    label(&format!("PreviewGallery.first_{key}"))
}

fn note(c: &ThemeColors, value: SharedString) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(c.text_secondary)
        .child(value)
}

fn action(
    c: &ThemeColors,
    id: &'static str,
    title: SharedString,
    primary: bool,
    click: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    command(c, id, primary)
        .h(px(34.))
        .child(title)
        .on_click(move |e, _, cx| {
            if e.standard_click() {
                click(cx);
            }
        })
}

fn bar(c: &ThemeColors, fraction: f32) -> Div {
    div()
        .w(relative(0.7))
        .h(px(8.))
        .rounded_full()
        .bg(c.progress_track)
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded_full()
                .bg(c.progress_fill),
        )
}

fn group(c: &ThemeColors, heading: &'static str, rows: impl IntoElement) -> Div {
    v_stack()
        .gap(px(9.))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(heading),
        )
        .child(
            v_stack()
                .w_full()
                .rounded(px(13.))
                .border_1()
                .border_color(c.border)
                .child(rows),
        )
}

fn row(
    c: &ThemeColors,
    title: impl Into<SharedString>,
    tail: impl IntoElement,
    separator: bool,
) -> Div {
    h_stack()
        .min_h(px(52.))
        .min_w(px(0.))
        .gap(px(12.))
        .px(px(12.))
        .items_center()
        .when(separator, |r| r.border_t_1().border_color(c.border))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(13.))
                .child(title.into()),
        )
        .child(tail)
}

pub(super) fn render(c: &ThemeColors, backdrop: Hsla, choice: Dialog, step: usize) -> AnyElement {
    let switch = move |scene, cx: &mut App| open(Dialog { scene, ..choice }, 0, cx);
    let (title, body, trailing) = match choice.scene {
        3 => {
            let coded = command(c, "first-preview-copy-code", false)
                .size(px(36.))
                .p(px(0.))
                .rounded_full()
                .bg(transparent_black())
                .child(themed_icon(
                    if step == 1 {
                        lucide_gpui::icon!(check)
                    } else {
                        lucide_gpui::icon!(copy)
                    },
                    16.,
                    c.text_muted,
                ))
                .on_click(move |_, _, cx| open(choice, 1, cx));
            let body = v_stack()
                .gap(px(18.))
                .child(
                    v_stack()
                        .items_center()
                        .gap(px(20.))
                        .child(
                            note(c, t!("Auth.device_dialog_hint"))
                                .text_size(px(13.))
                                .line_height(px(23.)),
                        )
                        .child(
                            h_stack()
                                .items_center()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .text_size(px(28.))
                                        .line_height(px(36.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("B M C B   L 2 0 8"),
                                )
                                .child(coded),
                        )
                        .child(
                            h_stack()
                                .items_center()
                                .gap(px(6.))
                                .h(px(23.))
                                .child(themed_icon(lucide_gpui::icon!(clock_3), 15., c.text_muted))
                                .child(
                                    note(
                                        c,
                                        if step > 0 {
                                            if step == 1 {
                                                t!("Auth.device_dialog_code_copied")
                                            } else {
                                                t!("Auth.device_dialog_link_copied")
                                            }
                                        } else {
                                            t!("Auth.device_dialog_waiting")
                                        },
                                    )
                                    .text_size(px(13.)),
                                ),
                        ),
                )
                .child(
                    div()
                        .h(px(48.))
                        .px(px(16.))
                        .rounded(px(12.))
                        .bg(c.surface)
                        .flex()
                        .items_center()
                        .text_size(px(13.))
                        .text_color(c.text_secondary)
                        .child(first_label(
                            "离线预览，设备代码仅作展示。",
                            "Offline preview; the device code is only an example.",
                        )),
                );
            let actions = c.system_actions();
            let copy = crate::ui::components::button::ghost_button(
                &actions,
                "first-preview-copy-link",
                "",
            )
            .h(px(36.))
            .text_color(actions.accent_text)
            .child(themed_icon(
                lucide_gpui::icon!(link),
                15.,
                actions.accent_text,
            ))
            .child(t!("Auth.device_dialog_copy_link"))
            .on_click(move |_, _, cx| open(choice, 2, cx));
            let footer = h_stack()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(copy)
                .child(
                    h_stack()
                        .gap(px(12.))
                        .child(
                            action(c, "first-preview-cancel", t!("common.cancel"), false, close)
                                .min_w(px(76.)),
                        )
                        .child(
                            command(&actions, "first-preview-open-login", true)
                                .h(px(34.))
                                .min_w(px(120.))
                                .child(themed_icon(
                                    lucide_gpui::icon!(arrow_up_right),
                                    15.,
                                    actions.btn_primary_text,
                                ))
                                .child(t!("Auth.device_dialog_open"))
                                .on_click(move |_, _, cx| switch(4, cx)),
                        ),
                );
            (t!("Auth.device_dialog_title"), body, footer)
        }
        4 => {
            let track = bar(c, 0.34);
            let progress = crate::ui::components::skeleton::skeleton_text(
                "first-sign-in-progress".into(),
                track,
            );
            let body = v_stack()
                .w_full()
                .items_center()
                .gap(px(15.))
                .pt(px(25.))
                .pb(px(20.))
                .child(progress)
                .child(div().text_size(px(14.)).child(text("reading")));
            (
                text("sign_in"),
                body,
                h_stack().child(action(
                    c,
                    "first-signin-cancel",
                    t!("common.cancel"),
                    false,
                    close,
                )),
            )
        }
        5 => {
            let profile = h_stack()
                .min_h(px(70.))
                .items_center()
                .gap(px(12.))
                .px(px(8.))
                .child(
                    img("images/map/entity/fox.png")
                        .size(px(48.))
                        .rounded(px(9.)),
                )
                .child(
                    v_stack()
                        .flex_1()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("MapleFox"),
                        )
                        .child(note(c, text("gamertag"))),
                )
                .child(themed_icon(
                    lucide_gpui::icon!(circle_check),
                    21.,
                    c.stat_green_text,
                ));
            let body = v_stack()
                .gap(px(10.))
                .child(profile)
                .child(note(c, text("xbox_footnote")).my(px(10.)));
            (
                text("success"),
                body,
                h_stack().child(action(
                    c,
                    "first-signin-done",
                    t!("PreviewGallery.fixture_finish"),
                    true,
                    close,
                )),
            )
        }
        6 => {
            let body = h_stack()
                .min_h(px(62.))
                .items_center()
                .gap(px(12.))
                .px(px(8.))
                .child(
                    center()
                        .size(px(42.))
                        .rounded(px(10.))
                        .flex_none()
                        .bg(c.danger.opacity(0.09))
                        .child(themed_icon(lucide_gpui::icon!(circle_alert), 20., c.danger)),
                )
                .child(
                    v_stack()
                        .min_w(px(0.))
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(first_label("设备代码已过期", "The device code expired")),
                        )
                        .child(note(
                            c,
                            first_label(
                                "请获取新代码，再回到浏览器确认。",
                                "Get a new code, then confirm it in your browser.",
                            ),
                        )),
                );
            let footer = h_stack()
                .gap(px(12.))
                .child(
                    action(c, "first-error-cancel", t!("common.cancel"), false, close)
                        .min_w(px(76.)),
                )
                .child(
                    action(
                        c,
                        "first-error-retry",
                        t!("Auth.retry_login"),
                        true,
                        move |cx| switch(3, cx),
                    )
                    .min_w(px(82.)),
                );
            (first_label("无法登录", "Couldn't sign in"), body, footer)
        }
        7 => {
            let windows = v_stack()
                .child(row(c, "Gaming Services", note(c, text("installed")), false))
                .child(row(c, text("visual_cpp"), note(c, text("ready")), true))
                .child(row(
                    c,
                    text("uwp_registration"),
                    action(c, "first-prereq-uwp", text("inspect"), false, move |cx| {
                        switch(8, cx)
                    }),
                    true,
                ));
            let linux = row(
                c,
                "Proton-GDK",
                action(
                    c,
                    "first-prereq-proton",
                    text("inspect"),
                    false,
                    move |cx| open(choice, 2, cx),
                ),
                false,
            );
            let body = v_stack()
                .gap(px(16.))
                .child(group(c, "Windows", windows))
                .child(group(c, "Linux", linux))
                .when(step > 0, |p| {
                    p.child(note(
                        c,
                        text(if step == 1 {
                            "repair_simulated"
                        } else {
                            "linux_simulated"
                        }),
                    ))
                });
            (
                text("prereq"),
                body,
                h_stack().child(action(
                    c,
                    "first-prereq-repair",
                    text("repair"),
                    false,
                    move |cx| open(choice, 1, cx),
                )),
            )
        }
        8 => {
            let toggle = |id: &'static str, bit| {
                ToggleSwitch::new(id, c, step & bit != 0, move |cx| {
                    open(choice, step ^ bit, cx)
                })
            };
            let entries = v_stack()
                .child(row(
                    c,
                    text("worlds_resources"),
                    note(c, text("sample_size")),
                    false,
                ))
                .child(
                    row(
                        c,
                        text("backup_path"),
                        action(c, "first-backup-folder", text("open"), false, move |cx| {
                            open(choice, step | 4, cx)
                        }),
                        true,
                    )
                    .min_h(px(57.)),
                )
                .child(row(
                    c,
                    text("fix_min"),
                    toggle("first-backup-minimize", 1),
                    true,
                ))
                .child(row(
                    c,
                    text("edit_appx"),
                    toggle("first-backup-appx", 2),
                    true,
                ));
            let body = v_stack()
                .gap(px(18.))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(21.))
                        .child(text("protect_note")),
                )
                .child(group(c, "LocalState", entries))
                .when(step & 4 != 0, |p| p.child(note(c, text("sample_path"))))
                .when(step & 8 != 0, |p| {
                    p.child(note(c, text("backup_simulated")))
                });
            let footer = h_stack()
                .gap(px(8.))
                .flex_wrap()
                .child(action(
                    c,
                    "first-backup-migration",
                    text("migration"),
                    false,
                    move |cx| switch(9, cx),
                ))
                .child(action(
                    c,
                    "first-backup-export",
                    text("export"),
                    true,
                    move |cx| open(choice, step | 8, cx),
                ));
            (text("protect"), body, footer)
        }
        _ => unreachable!("isolated first-use gallery scenes"),
    };
    let handle = modal::DismissHandle::new();
    let title_close = handle.clone();
    let footer = if choice.scene == 3 {
        // This scene supplies its own full-width left/right alignment. An
        // empty leading flex child would wrap it and create a blank 9px row.
        div()
            .flex_none()
            .px(px(22.))
            .py(px(15.))
            .border_t_1()
            .border_color(c.border)
            .child(trailing)
    } else {
        dialog::actions(c, div(), trailing)
    };
    let card = dialog::container(c, px(472.))
        .child(dialog::title_bar(c, title, move |cx| {
            title_close.dismiss(cx)
        }))
        .child(
            div()
                .id(("preview-first-use", choice.scene))
                .min_h(px(0.))
                .flex_shrink()
                .px(px(24.))
                .pt(px(6.))
                .pb(px(18.))
                .overflow_y_scrollbar()
                .child(body),
        )
        .child(footer);
    modal::dismissible_layer(
        card,
        backdrop,
        Rc::new(close),
        modal::DismissOptions::default().with_handle(handle),
    )
}
