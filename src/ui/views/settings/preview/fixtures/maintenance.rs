use super::*;
use crate::i18n::Locale;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::{slider::Slider, toast, toggle_switch::ToggleSwitch};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

fn tr(zh: &'static str, en: &'static str) -> SharedString {
    match crate::ui::state::i18n::global_i18n().locale() {
        Locale::ZhCn | Locale::ZhTw => zh.into(),
        _ => en.into(),
    }
}

fn row(c: &ThemeColors, title: SharedString, control: impl IntoElement, divider: bool) -> Div {
    h_stack()
        .w_full()
        .min_h(px(52.))
        .items_center()
        .justify_between()
        .gap(px(10.))
        .px(px(12.))
        .when(divider, |row| row.border_t_1().border_color(c.border))
        .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).child(title))
        .child(control)
}

fn heading(text: SharedString) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn group(c: &ThemeColors, title: SharedString, rows: impl IntoElement) -> Div {
    v_stack().gap(px(9.)).child(heading(title)).child(
        v_stack()
            .w_full()
            .rounded(px(13.))
            .border_1()
            .border_color(c.border)
            .child(rows),
    )
}

fn note(c: &ThemeColors, text: SharedString) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(c.text_secondary)
        .child(text)
}

const DEFAULT_FORM: usize = (65 << 8) | (1 << 15);
const DISABLE_NOTICES: usize = 1 << 6;
const DISCARD_PACKAGE: usize = 1 << 7;

fn set_form(choice: Dialog, cx: &mut App, update: impl FnOnce(usize) -> usize) {
    cx.update_global(|state: &mut SettingsPageState, _| {
        if let Some((active, step)) = state.preview_dialog.as_mut()
            && *active == choice
        {
            *step = update(if *step == 0 { DEFAULT_FORM } else { *step });
        }
    });
}

pub(super) fn form(c: &ThemeColors, choice: Dialog, step: usize) -> AnyElement {
    let step = if step == 0 { DEFAULT_FORM } else { step };
    let select = |id: &'static str, list: Vec<SharedString>, shift: usize, enabled: bool| {
        let index = ((step >> shift) & 7).min(list.len() - 1);
        Dropdown::new(
            id,
            c,
            px(146.),
            list[index].clone(),
            list.into_iter().map(DropdownOption::from).collect(),
            index,
            enabled,
            move |index, _, cx| {
                set_form(choice, cx, |value| {
                    (value & !(7 << shift)) | (index << shift)
                })
            },
        )
        .with_height(px(38.))
        .fit_trigger_label()
    };
    let keep = step & DISCARD_PACKAGE == 0;
    let accent = c.system_actions();
    let check = crate::ui::components::button::command(&accent, "preview-form-keep-package", keep)
        .size(px(17.))
        .min_w(px(17.))
        .p(px(0.))
        .rounded(px(5.))
        .child(if keep {
            themed_icon(lucide_gpui::icon!(check), 12., accent.btn_primary_text).into_any_element()
        } else {
            div().into_any_element()
        })
        .on_click(move |_, _, cx| set_form(choice, cx, |value| value ^ DISCARD_PACKAGE));
    v_stack()
        .gap(px(15.))
        .child(group(
            c,
            tr("选择", "Selection"),
            v_stack()
                .child(
                    row(
                        c,
                        tr("游戏库排序", "Library sort"),
                        select(
                            "preview-form-order",
                            vec![
                                tr("最近使用", "Recently used"),
                                tr("名称升序", "Name ascending"),
                                tr("最长游玩", "Most played"),
                            ],
                            0,
                            true,
                        ),
                        false,
                    )
                    .min_h(px(58.)),
                )
                .child(
                    row(
                        c,
                        tr("资源类型", "Resource type"),
                        select(
                            "preview-form-resource",
                            vec![
                                tr("全部", "All"),
                                tr("附加组件", "Add-ons"),
                                tr("地图", "Maps"),
                                tr("纹理包", "Texture packs"),
                                tr("皮肤包", "Skin packs"),
                                tr("脚本", "Scripts"),
                            ],
                            3,
                            true,
                        ),
                        true,
                    )
                    .min_h(px(58.)),
                )
                .child(
                    row(
                        c,
                        tr("下载节点", "Download node"),
                        select(
                            "preview-form-node",
                            vec![tr("自动选择", "Automatic")],
                            0,
                            false,
                        ),
                        true,
                    )
                    .min_h(px(58.)),
                ),
        ))
        .child(group(
            c,
            tr("调整", "Adjust"),
            v_stack()
                .child(row(
                    c,
                    tr("启用通知", "Enable notifications"),
                    ToggleSwitch::new(
                        "preview-form-notice",
                        c,
                        step & DISABLE_NOTICES == 0,
                        move |cx| set_form(choice, cx, |value| value ^ DISABLE_NOTICES),
                    ),
                    false,
                ))
                .child(row(
                    c,
                    tr("保留安装包", "Keep installation package"),
                    check,
                    true,
                ))
                .child(row(
                    c,
                    tr("显示比例", "Display scale"),
                    Slider::new(
                        "preview-form-scale",
                        &accent,
                        0.,
                        100.,
                        ((step >> 8) & 127) as f32,
                        move |scale, cx| {
                            set_form(choice, cx, |value| {
                                (value & !(127 << 8)) | ((scale.round() as usize) << 8)
                            })
                        },
                    )
                    .width(px(129.)),
                    true,
                )),
        ))
        .child(note(
            c,
            tr(
                "这里的选择仅用于预览。",
                "The controls affect only this preview.",
            ),
        ))
        .into_any_element()
}

static RUN: AtomicUsize = AtomicUsize::new(1);

pub(in crate::ui::views::settings::preview) fn start_network(choice: Dialog, cx: &mut App) {
    let token = RUN.fetch_add(1, Ordering::Relaxed) << 3;
    cx.update_global(|state: &mut SettingsPageState, _| {
        state.preview_dialog = Some((choice, token))
    });
    cx.spawn(async move |cx| {
        for index in 0..5 {
            cx.background_executor()
                .timer(Duration::from_millis(if index == 0 { 350 } else { 165 }))
                .await;
            let current = cx.update(|cx| {
                cx.update_global(|state: &mut SettingsPageState, _| {
                    if let Some((active, step)) = state.preview_dialog.as_mut()
                        && *active == choice
                        && (*step & !7) == token
                    {
                        *step = token | (index + 1);
                        return true;
                    }
                    false
                })
            })?;
            if !current {
                break;
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

pub(super) fn network(c: &ThemeColors, step: usize) -> AnyElement {
    let sites = [
        (
            tr("Microsoft 登录", "Microsoft sign-in"),
            SharedString::from("42 ms"),
        ),
        (SharedString::from("Xbox"), SharedString::from("61 ms")),
        (SharedString::from("GitHub"), SharedString::from("103 ms")),
        (
            SharedString::from("CurseForge"),
            SharedString::from("92 ms"),
        ),
        (tr("NAT 类型", "NAT type"), tr("开放", "Open")),
    ];
    v_stack()
        .gap(px(14.))
        .child(note(
            c,
            tr(
                "模拟网络环境 · 未向外部发起请求",
                "Simulated network · no external requests are made",
            ),
        ))
        .child(
            v_stack().children(
                sites
                    .into_iter()
                    .enumerate()
                    .map(|(index, (site, result))| {
                        let done = index < (step & 7);
                        row(
                            c,
                            site,
                            div()
                                .text_size(px(13.))
                                .text_color(if done {
                                    c.stat_green_text
                                } else {
                                    c.text_secondary
                                })
                                .child(if done {
                                    result
                                } else {
                                    tr("检测中…", "Checking…")
                                }),
                            index != 0,
                        )
                        .px(px(0.))
                    }),
            ),
        )
        .into_any_element()
}

fn sample_report(game: bool) -> SharedString {
    if game {
        tr(
            "Exit code 1 · Minecraft 1.21.120\n资源加载中断\n[Resource] Could not resolve pack dependency\n[Exit] Process ended",
            "Exit code 1 · Minecraft 1.21.120\nResource loading interrupted\n[Resource] Could not resolve pack dependency\n[Exit] Process ended",
        )
    } else {
        tr(
            "BMCBL 0.2.3 · Windows x64 · DX11\n[Startup] LocalState initialization failed\n[Storage] Access denied: <用户目录>/BMCBL\n[Exit] Unexpected shutdown",
            "BMCBL 0.2.3 · Windows x64 · DX11\n[Startup] LocalState initialization failed\n[Storage] Access denied: <user folder>/BMCBL\n[Exit] Unexpected shutdown",
        )
    }
}

fn sample_link(
    c: &ThemeColors,
    id: &'static str,
    title: SharedString,
    message: SharedString,
) -> Stateful<Div> {
    command(&c.system_actions(), id, false)
        .h(px(36.))
        .px(px(6.))
        .bg(transparent_black())
        .border_color(transparent_black())
        .text_color(c.system_actions().accent_text)
        .child(title)
        .on_click(move |_, _, cx| {
            toast::push(cx, message.clone());
        })
}

pub(super) fn report(c: &ThemeColors, game: bool) -> AnyElement {
    let sample = sample_report(game);
    let lines = sample.lines().map(SharedString::from).collect::<Vec<_>>();
    v_stack().gap(px(14.))
        .child(h_stack().items_center().gap(px(16.)).py(px(6.))
            .child(center().size(px(48.)).flex_none().rounded(px(12.)).bg(c.surface)
                .child(themed_icon(lucide_gpui::icon!(triangle_alert), 22., rgb(0xc77717).into())))
            .child(v_stack().min_w(px(0.)).gap(px(4.))
                .child(heading(if game { tr("缺少资源包依赖", "Missing resource-pack dependency") }
                    else { tr("无法读取启动器目录", "Cannot read launcher directory") }))
                .child(note(c, if game { tr("检查最近导入的行为包和资源包是否配套。", "Check whether recently imported behavior and resource packs match.") }
                    else { tr("检查数据目录位置和读写权限。", "Check the data folder location and its read/write permissions.") }))))
        .child(heading(tr("诊断报告", "Diagnostic report")))
        .child(v_stack().px(px(11.)).py(px(9.)).rounded(px(10.)).border_1().border_color(c.border)
            .bg(c.surface).min_h(px(161.)).text_size(px(13.)).line_height(px(20.)).font_family("Consolas")
            .children(lines.into_iter().map(|line| div().min_h(px(20.)).whitespace_normal().child(line)))
            )
        .child(note(c, tr("示例报告 · 用户路径已隐藏，尚未上报。", "Example report · user paths are hidden; nothing was submitted.")))
        .child(h_stack().gap(px(12.)).flex_wrap()
            .child(sample_link(c, "preview-report-export", tr("导出诊断包", "Export diagnostic bundle"),
                tr("仅演示导出，未写入文件。", "Export preview only; no file was written.")))
            .child(sample_link(c, "preview-report-issue", "GitHub Issue".into(),
                tr("仅演示反馈入口，未打开网站。", "Feedback preview only; no website opened.")))
            .child(sample_link(c, "preview-report-submit", tr("上报到 Sentry", "Report to Sentry"),
                tr("仅演示上报，未发送诊断信息。", "Report preview only; no diagnostics were sent."))))
        .into_any_element()
}

pub(super) fn update_example(c: &ThemeColors) -> AnyElement {
    let lines = [
        tr(
            "在游戏库里直接切换实例与分类。",
            "Switch instances and categories right in the library.",
        ),
        tr(
            "在任务页集中查看下载与安装进度。",
            "See download and install progress together in Tasks.",
        ),
        tr(
            "调整搜索、弹窗和主题设置的细节。",
            "Refined search, dialogs, and theme settings.",
        ),
    ];
    v_stack()
        .w_full()
        .gap(px(8.))
        .child(
            h_stack()
                .min_h(px(86.))
                .items_center()
                .gap(px(14.))
                .px(px(8.))
                .child(
                    center()
                        .size(px(48.))
                        .flex_none()
                        .rounded(px(12.))
                        .bg(c.accent_wash)
                        .child(themed_icon(
                            lucide_gpui::icon!(arrow_down_to_line),
                            21.,
                            c.accent_text,
                        )),
                )
                .child(
                    v_stack()
                        .min_w(px(0.))
                        .gap(px(4.))
                        .child(heading("BMCBL 0.2.4".into()))
                        .child(note(c, tr("正式版 · 示例", "Release · Example"))),
                ),
        )
        .child(heading(tr("更新内容", "What's new")).mt(px(7.)))
        .child(
            v_stack()
                .w_full()
                .px(px(16.))
                .py(px(12.))
                .rounded(px(13.))
                .bg(c.surface)
                .border_1()
                .border_color(c.border)
                .children(
                    lines
                        .into_iter()
                        .map(|line| note(c, format!("• {line}").into()).line_height(px(26.))),
                ),
        )
        .child(
            note(
                c,
                tr(
                    "示例版本 · 不会下载或重启应用",
                    "Example release · no downloads or restart",
                ),
            )
            .line_height(px(21.)),
        )
        .into_any_element()
}

pub(in crate::ui::views::settings::preview) fn footer(c: &ThemeColors, choice: Dialog) -> Div {
    let c = c.system_actions();
    let finish = || {
        command(&c, "preview-maintenance-finish", true)
            .h(px(34.))
            .min_w(px(76.))
            .child(tr("完成", "Done"))
            .on_click(|_, _, cx| close(cx))
    };
    match choice.scene {
        38 => dialog::actions(
            &c,
            command(&c, "preview-update-later", false)
                .h(px(34.))
                .min_w(px(82.))
                .child(tr("稍后提醒", "Remind me later"))
                .on_click(|_, _, cx| close(cx)),
            command(&c, "preview-update-simulate", true)
                .h(px(34.))
                .min_w(px(107.))
                .child(tr("模拟更新", "Simulate update"))
                .on_click(|_, _, cx| {
                    close(cx);
                    toast::push(cx, t!("TopNav.preview_isolated"));
                }),
        ),
        39 => dialog::actions(
            &c,
            command(&c, "preview-maintenance-proxy", false)
                .child(tr("代理设置", "Proxy settings"))
                .on_click(move |_, _, cx| {
                    open(
                        Dialog {
                            scene: 43,
                            ..choice
                        },
                        0,
                        cx,
                    )
                }),
            command(&c, "preview-maintenance-retest", true)
                .child(themed_icon(
                    lucide_gpui::icon!(refresh_cw),
                    14.,
                    c.btn_primary_text,
                ))
                .child(tr("重新测试", "Retest"))
                .on_click(move |_, _, cx| start_network(choice, cx)),
        ),
        40 | 41 => dialog::actions(
            &c,
            command(&c, "preview-maintenance-copy", false)
                .h(px(34.))
                .min_w(px(107.))
                .child(themed_icon(lucide_gpui::icon!(copy), 14., c.text_secondary))
                .child(tr("复制报告", "Copy report"))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        sample_report(choice.scene == 40).to_string(),
                    ));
                    toast::success(cx, tr("已复制示例报告。", "Example report copied."));
                }),
            finish(),
        ),
        _ => dialog::actions(&c, div(), finish()),
    }
}

pub(in crate::ui::views::settings::preview) fn report_title(scene: usize) -> Option<SharedString> {
    match scene {
        38 => Some(tr("发现新版本", "Update available")),
        40 => Some(tr("Minecraft 异常退出", "Minecraft exited unexpectedly")),
        41 => Some(tr("BMCBL 异常退出", "BMCBL exited unexpectedly")),
        _ => None,
    }
}
