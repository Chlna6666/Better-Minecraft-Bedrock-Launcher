use super::*;
use crate::i18n::Locale;
use crate::ui::components::{
    dropdown::{Dropdown, DropdownOption},
    toast,
};

fn txt(zh: &'static str, en: &'static str) -> SharedString {
    match crate::ui::state::i18n::global_i18n().locale() {
        Locale::ZhCn | Locale::ZhTw => zh.into(),
        _ => en.into(),
    }
}

fn text(c: &ThemeColors, value: SharedString) -> Div {
    div()
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(c.text_secondary)
        .child(value)
}

fn row(c: &ThemeColors, name: SharedString, value: impl IntoElement, divider: bool) -> Div {
    h_stack()
        .min_h(px(52.))
        .items_center()
        .justify_between()
        .gap(px(10.))
        .when(divider, |row| row.border_t_1().border_color(c.border))
        .child(div().min_w(px(0.)).text_size(px(13.)).child(name))
        .child(value)
}

pub(super) fn delete_confirmation(c: &ThemeColors) -> AnyElement {
    text(c, txt("地图文件和本地编辑记录将一同移除。已导出的备份会保留。",
        "The world files and local edit history would be removed. Exported backups would be kept."))
        .into_any_element()
}

fn sample_worlds() -> [(SharedString, SharedString); 3] {
    [
        (
            txt("风车山谷", "Windmill Valley"),
            txt(
                "生存 · 342 MB · 今天 11:20",
                "Survival · 342 MB · Today 11:20",
            ),
        ),
        (
            txt("深岩矿井", "Deepslate Mine"),
            txt("冒险 · 128 MB · 昨天", "Adventure · 128 MB · Yesterday"),
        ),
        (
            txt("中央车站", "Central Station"),
            txt("创造 · 216 MB · 12 月 8 日", "Creative · 216 MB · Dec 8"),
        ),
    ]
}

pub(super) fn world_title(step: usize) -> Option<SharedString> {
    sample_worlds()
        .get(step.checked_sub(1)?)
        .map(|(title, _)| title.clone())
}

pub(super) fn world_picker(c: &ThemeColors, choice: Dialog) -> AnyElement {
    v_stack()
        .children(
            sample_worlds()
                .into_iter()
                .enumerate()
                .map(|(index, (name, detail))| {
                    div()
                        .id(("preview-world-pick", index))
                        .w_full()
                        .min_h(px(if index == 0 { 73.5 } else { 74.5 }))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .tab_stop(true)
                        .cursor_pointer()
                        .when(index != 0, |item| item.border_t_1().border_color(c.border))
                        .hover(|item| item.bg(c.surface_hover))
                        .child(themed_icon(lucide_gpui::icon!(map), 21., c.text_secondary))
                        .child(
                            v_stack()
                                .flex_1()
                                .min_w(px(0.))
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(name),
                                )
                                .child(text(c, detail)),
                        )
                        .child(themed_icon(
                            lucide_gpui::icon!(chevron_right),
                            17.,
                            c.text_secondary,
                        ))
                        .on_click(move |_, _, cx| {
                            open(
                                Dialog {
                                    scene: 31,
                                    ..choice
                                },
                                index + 1,
                                cx,
                            )
                        })
                }),
        )
        .into_any_element()
}

pub(super) fn slime(c: &ThemeColors, choice: Dialog, step: usize) -> AnyElement {
    let opts = [
        (
            txt("范围", "Range"),
            vec![
                txt("当前视野", "Current view"),
                txt("选区", "Selection"),
                txt("玩家附近", "Near player"),
            ],
        ),
        (
            txt("候选", "Candidate"),
            vec![
                "2 × 2".into(),
                "2 × 3".into(),
                "3 × 3".into(),
                txt("任意连片", "Any contiguous group"),
            ],
        ),
        (
            txt("扫描深度", "Scan depth"),
            vec![
                txt("1024 格", "1024 blocks"),
                txt("2048 格", "2048 blocks"),
                txt("4096 格", "4096 blocks"),
            ],
        ),
    ];
    v_stack()
        .children(opts.into_iter().enumerate().map(|(field, (name, values))| {
            let shift = field * 2;
            let selection = ((step >> shift) & 3).min(values.len() - 1);
            let select = Dropdown::new(
                ("preview-slime-setting", field),
                c,
                px(168.),
                values[selection].clone(),
                values.into_iter().map(DropdownOption::from).collect(),
                selection,
                true,
                move |index, _, cx| {
                    cx.update_global(|state: &mut SettingsPageState, _| {
                        if let Some((current, step)) = state.preview_dialog.as_mut()
                            && *current == choice
                        {
                            *step = (*step & !(3 << shift)) | (index << shift);
                        }
                    });
                },
            )
            .with_height(px(38.)).fit_trigger_label();
            row(c, name, select, field != 0).min_h(px(58.))
        }))
        .into_any_element()
}

pub(in crate::ui::views::settings::preview) fn title(
    scene: usize,
    step: usize,
) -> Option<SharedString> {
    match scene {
        28 => Some(txt("删除「风车山谷」？", "Delete Windmill Valley?")),
        31 => world_title(step),
        36 => Some(txt("史莱姆区块分析", "Slime chunk analysis")),
        _ => None,
    }
}

pub(in crate::ui::views::settings::preview) fn footer(c: &ThemeColors, choice: Dialog) -> Div {
    let accent = c.system_actions();

    match choice.scene {
        28 => dialog::actions(
            c,
            dialog::confirm_cancel_button(c, "preview-delete-cancel", txt("取消", "Cancel"))
                .on_click(|_, _, cx| close(cx)),
            dialog::confirm_danger_button(c, "preview-delete-confirm", txt("删除", "Delete"))
            .on_click(|_, _, cx| {
                close(cx);
                toast::push(
                    cx,
                    txt(
                        "已演示删除确认，未删除地图。",
                        "Deletion confirmed in preview; no world was deleted.",
                    ),
                );
            }),
        ).gap(px(12.)),
        30 => dialog::actions(
            c,
            div(),
            command(c, "preview-world-import", false)
                .h(px(34.))
                .min_w(px(107.))
                .child(themed_icon(
                    lucide_gpui::icon!(upload),
                    14.,
                    c.text_secondary,
                ))
                .child(txt("导入地图", "Import world"))
                .on_click(move |_, _, cx| {
                    open(
                        Dialog {
                            scene: 24,
                            ..choice
                        },
                        0,
                        cx,
                    )
                }),
        ),
        _ => dialog::actions(
            c,
            div(),
            command(&accent, "preview-slime-scan", true)
                .child(themed_icon(
                    lucide_gpui::icon!(search),
                    14.,
                    accent.btn_primary_text,
                ))
                .child(txt("扫描", "Scan"))
                .on_click(|_, _, cx| {
                    close(cx);
                    toast::push(
                        cx,
                        txt(
                            "已演示扫描操作，未访问世界存档。",
                            "Scan preview only; no world save was accessed.",
                        ),
                    );
                }),
        ),
    }
}
