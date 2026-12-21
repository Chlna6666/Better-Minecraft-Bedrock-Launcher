use crate::{Lab, Page, Timing, Unit, metrics};
use gpui::{
    AnyElement, Bounds, Context, Div, FontWeight, Window, canvas, div, fill, point, prelude::*, px,
    relative, rgb, size,
};

const BG: u32 = 0x0d131c;
const PANEL: u32 = 0x121b26;
const EDGE: u32 = 0x273341;
const HINT: u32 = 0x92a6bd;
const FG: u32 = 0xe6edf6;
const ACCENT: u32 = 0x62e0c2;

fn row() -> Div {
    div().flex().items_center()
}
fn panel() -> Div {
    div()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(EDGE))
        .rounded(px(10.))
        .overflow_hidden()
}
fn value(n: u64) -> String {
    if n == 0 {
        "—".into()
    } else {
        format!("{:.2}", n as f64 / 1000.)
    }
}
fn mib(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "—".to_string(),
        |b| format!("{:.1}", b as f64 / 1048576.),
    )
}

fn memory_bar(m: metrics::Memory, wide: bool) -> Div {
    let pair = |name: &'static str, current: Option<u64>, peak: Option<u64>| {
        row()
            .gap_2()
            .child(name)
            .child(
                div()
                    .text_color(rgb(FG))
                    .child(format!("{} / {}", mib(current), mib(peak))),
            )
    };
    row()
        .flex_1()
        .justify_between()
        .gap_2()
        .child(div().text_color(rgb(ACCENT)).child("当前 / 峰值  ·  MiB"))
        .child(pair(
            "工作集",
            m.working_set_bytes,
            m.peak_working_set_bytes,
        ))
        .child(pair("私有提交", m.private_bytes, m.peak_private_bytes))
        .when(wide, |d| {
            d.child(pair(
                "帧存储",
                Some(m.frame_storage_bytes as u64),
                Some(m.peak_frame_storage_bytes as u64),
            ))
            .child(pair(
                "元素池",
                Some(m.element_arena_bytes as u64),
                Some(m.peak_element_arena_bytes as u64),
            ))
        })
        .child(pair(
            "GPU 估算",
            Some(m.gpu_estimated_bytes as u64),
            Some(m.peak_gpu_estimated_bytes as u64),
        ))
        .child(
            row().gap_2().child("图集").child(
                div()
                    .text_color(rgb(FG))
                    .child(mib(Some(m.atlas_bytes as u64))),
            ),
        )
}

fn line(name: &'static str, v: String) -> Div {
    row()
        .w_full()
        .justify_between()
        .h(px(25.))
        .text_color(rgb(HINT))
        .child(name)
        .child(div().text_color(rgb(FG)).child(v))
}

impl Lab {
    fn toolbar(&self, cx: &Context<Self>) -> Div {
        let auto = self.config.auto;
        let active = self.run.is_some();
        row()
            .w_full()
            .h(px(62.))
            .flex_shrink_0()
            .justify_between()
            .child(
                row()
                    .gap_3()
                    .child(
                        row().gap(px(3.)).children(
                            [12., 21., 16., 25.]
                                .into_iter()
                                .map(|h| div().w(px(4.)).h(px(h)).rounded_full().bg(rgb(ACCENT))),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::BOLD)
                            .child("GPUI"),
                    )
                    .child(div().text_size(px(15.)).child("性能实验室")),
            )
            .child(
                row()
                    .gap_3()
                    .child(div().text_color(rgb(HINT)).child("时长"))
                    .child(row().rounded(px(7.)).bg(rgb(PANEL)).p(px(3.)).children(
                        [(15, "15 秒"), (60, "1 分"), (300, "5 分")].map(|(seconds, label)| {
                            let selected = self.config.timing.unit == Unit::Seconds
                                && self.config.timing.samples == seconds;
                            row()
                                .id(("duration", seconds))
                                .w(px(49.))
                                .h(px(26.))
                                .justify_center()
                                .rounded(px(5.))
                                .text_color(rgb(if selected { FG } else { HINT }))
                                .when(selected, |d| d.bg(rgb(0x304154)))
                                .when(!auto && !selected, |d| {
                                    d.cursor_pointer().hover(|d| d.bg(rgb(EDGE))).on_click(
                                        cx.listener(move |lab, _, _, cx| {
                                            lab.config.timing = Timing::seconds(seconds);
                                            lab.report.pages.clear();
                                            lab.start(lab.page, false, cx);
                                        }),
                                    )
                                })
                                .child(label)
                        }),
                    ))
                    .child(div().text_color(rgb(HINT)).child("负载"))
                    .child(
                        row()
                            .rounded(px(7.))
                            .bg(rgb(PANEL))
                            .p(px(3.))
                            .children([1, 2, 4].map(|load| {
                                let selected = load == self.config.load;
                                row()
                                    .id(("load", load))
                                    .w(px(43.))
                                    .h(px(26.))
                                    .justify_center()
                                    .rounded(px(5.))
                                    .text_color(rgb(if selected { FG } else { HINT }))
                                    .when(selected, |button| button.bg(rgb(0x304154)))
                                    .when(!auto && !selected, |button| {
                                        button.cursor_pointer().hover(|d| d.bg(rgb(EDGE))).on_click(
                                            cx.listener(move |lab, _, _, cx| {
                                                lab.config.load = load;
                                                lab.report.pages.clear();
                                                lab.start(lab.page, false, cx);
                                            }),
                                        )
                                    })
                                    .child(format!("{load}×"))
                            })),
                    )
                    .when(self.page.is_some() && !auto, |bar| {
                        bar.when(!self.sequence, |d| {
                            d.child(
                                row()
                                    .id("loop")
                                    .h(px(32.))
                                    .px_3()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .hover(|d| d.bg(rgb(EDGE)))
                                    .text_color(rgb(if self.repeat { ACCENT } else { HINT }))
                                    .on_click(cx.listener(|lab, _, _, cx| {
                                        lab.repeat = !lab.repeat;
                                        if lab.repeat && lab.run.is_none() {
                                            lab.start(lab.page, false, cx)
                                        } else {
                                            cx.notify()
                                        }
                                    }))
                                    .child(if self.repeat { "循环中" } else { "循环" }),
                            )
                        })
                        .child(
                            row()
                                .id("stop-replay")
                                .h(px(32.))
                                .px_3()
                                .rounded(px(6.))
                                .bg(rgb(EDGE))
                                .cursor_pointer()
                                .hover(|d| d.bg(rgb(0x36475d)))
                                .on_click(cx.listener(|lab, _, _, cx| {
                                    if lab.run.is_some() {
                                        lab.run = None;
                                        lab.repeat = false;
                                        lab.sequence = false;
                                        cx.notify();
                                    } else {
                                        lab.start(lab.page, false, cx);
                                    }
                                }))
                                .child(if active { "停止" } else { "重新测试" }),
                        )
                    })
                    .child(
                        row()
                            .id("all")
                            .px_4()
                            .h(px(32.))
                            .rounded(px(6.))
                            .bg(rgb(ACCENT))
                            .text_color(rgb(BG))
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!auto, |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|d| d.bg(rgb(0x9cebd6)))
                                    .on_click(cx.listener(|lab, _, _, cx| {
                                        lab.report.pages.clear();
                                        lab.start(Some(Page::ALL[0]), true, cx);
                                    }))
                            })
                            .child(if auto {
                                "自动测试中"
                            } else {
                                "分项轮测"
                            }),
                    ),
            )
    }

    fn tabs(&self, cx: &Context<Self>) -> Div {
        let extension = self.page.filter(|page| !Page::ALL.contains(page));
        row()
            .h(px(44.))
            .flex_shrink_0()
            .w_full()
            .border_b_1()
            .border_color(rgb(EDGE))
            .children(
                std::iter::once(None)
                    .chain(Page::ALL.into_iter().map(Some))
                    .enumerate()
                    .map(|(i, page)| {
                        let selected = self.page == page;
                        row()
                            .id(("scene", i))
                            .h_full()
                            .justify_center()
                            .flex_1()
                            .min_w_0()
                            .border_b_2()
                            .border_color(rgb(if selected { ACCENT } else { BG }))
                            .text_color(rgb(if selected { ACCENT } else { HINT }))
                            .when(!self.config.auto, |d| {
                                d.cursor_pointer()
                                    .hover(|d| d.text_color(rgb(FG)))
                                    .on_click(
                                        cx.listener(move |lab, _, _, cx| {
                                            lab.start(page, false, cx)
                                        }),
                                    )
                            })
                            .child(page.map_or("总览", Page::title))
                    }),
            )
            .child(
                row()
                    .id("additional-stress-scenes")
                    .h_full()
                    .w(px(112.))
                    .flex_none()
                    .justify_center()
                    .border_b_2()
                    .border_color(rgb(if extension.is_some() { ACCENT } else { BG }))
                    .text_color(rgb(if extension.is_some() { ACCENT } else { HINT }))
                    .when(!self.config.auto, |button| {
                        button.cursor_pointer().hover(|button| button.text_color(rgb(FG)))
                            .on_click(cx.listener(|lab, _, _, cx| lab.start(None, false, cx)))
                    })
                    .child(extension.map_or_else(|| "扩展测试".into(), |page| format!("扩展 · {}", page.title()))),
            )
    }

    fn overview(&self, cx: &Context<Self>) -> Div {
        let column = |text: String| div().w(px(79.)).text_right().child(text);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("场景测试"),
                    )
                    .child(
                        div().text_color(rgb(HINT)).child(
                            "选择场景开始测试    ·    延迟单位为 ms，工作集采样峰值单位为 MiB",
                        ),
                    ),
            )
            .child(
                panel()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        row()
                            .px_4()
                            .h(px(36.))
                            .flex_shrink_0()
                            .bg(rgb(0x1b2735))
                            .text_color(rgb(HINT))
                            .child(div().w(px(148.)).child("场景"))
                            .child(div().flex_1().child("测试内容"))
                            .child(column("提交 FPS".into()))
                            .child(column("P95".into()))
                            .child(column("P99".into()))
                            .child(column("峰值内存".into()))
                            .child(column("判定".into())),
                    )
                    .children(Page::available().enumerate().map(|(i, page)| {
                        let result = self.report.get(page);
                        let status = result.map_or("待测", |r| r.status());
                        row()
                            .px_4()
                            .id(("open", i))
                            .border_t_1()
                            .border_color(rgb(EDGE))
                            .flex_1()
                            .min_h_0()
                            .cursor_pointer()
                            .hover(|d| d.bg(rgb(0x1d2e3e)))
                            .on_click(
                                cx.listener(move |lab, _, _, cx| lab.start(Some(page), false, cx)),
                            )
                            .child(
                                row()
                                    .w(px(148.))
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_color(rgb(page.color()))
                                            .child(format!("{:02}", i + 1)),
                                    )
                                    .child(
                                        div().font_weight(FontWeight::MEDIUM).child(page.title()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_color(rgb(HINT))
                                    .child(page.description()),
                            )
                            .child(column(result.map_or_else(
                                || "—".into(),
                                |r| format!("{:.1}", r.submitted_fps),
                            )))
                            .child(column(value(result.map_or(0, |r| r.cost().p95))))
                            .child(column(value(result.map_or(0, |r| r.cost().p99))))
                            .child(column(mib(
                                result.and_then(|r| r.memory.peak_working_set_bytes)
                            )))
                            .child(column(status.into()).text_color(rgb(status_color(status))))
                    })),
            )
    }

    fn hud_run(&self) -> Option<&metrics::Run> {
        self.run.as_ref().map(|run| self.oracle_hud.as_deref().unwrap_or(run))
    }

    fn inspector(&self, page: Page, tall: bool, budget: f32) -> Div {
        let live = self.hud_run();
        let timing = self.config.timing;
        let result = self.report.get(page).filter(|_| live.is_none());
        let costs = live.map_or_else(
            || result.map_or_else(Vec::new, |r| r.recent_costs()),
            |r| r.recent_costs(page),
        );
        let d = result.map_or_else(
            || metrics::distribution(costs.iter().copied()),
            |r| r.cost(),
        );
        let fps = live.map_or_else(|| result.map_or(0., |r| r.submitted_fps), |r| r.fps());
        let state = if let Some(run) = live {
            if run.warming_up() {
                "预热中"
            } else {
                "采样中"
            }
        } else {
            result.map_or("已停止", |r| r.status())
        };
        let n = live.map_or_else(|| result.map_or(0, |r| r.samples), |r| r.samples);
        let warming = live.is_some_and(metrics::Run::warming_up);
        let target = if warming {
            timing.warmup
        } else {
            timing.samples
        };
        let progress = live
            .map_or_else(
                || result.map_or(0., |_| target as f64),
                |r| r.progress(timing),
            )
            .min(target as f64);
        let progress_text = match timing.unit {
            Unit::Frames => format!("{} / {target} 帧", progress as usize),
            Unit::Seconds => format!("{progress:.1} / {target} 秒"),
        };
        let nodes = live.map_or_else(
            || result.map_or(0, |r| r.peak_nodes),
            |r| r.snapshot.layout_nodes,
        );
        let primitives = live.map_or_else(
            || result.map_or(0, |r| r.peak_primitives),
            |r| r.snapshot.scene_primitives,
        );
        let memory = live.map_or_else(
            || result.map_or_else(metrics::Memory::default, |r| r.memory),
            |r| r.memory,
        );
        panel()
            .w(px(218.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .p_4()
            .text_size(px(12.))
            .child(
                row()
                    .justify_between()
                    .child(div().text_color(rgb(HINT)).child("提交 FPS"))
                    .child(div().text_color(rgb(status_color(state))).child(state)),
            )
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(32.))
                    .child(if fps > 0. {
                        format!("{fps:.1}")
                    } else {
                        "—".into()
                    }),
            )
            .child(
                div()
                    .my_2()
                    .text_color(rgb(HINT))
                    .child(if page.presentation_only() {
                        "渲染线程耗时  /  ms"
                    } else {
                        "前台构帧耗时  /  ms"
                    }),
            )
            .child(chart(costs, budget))
            .child(line("P50", value(d.p50)))
            .child(line("P95", value(d.p95)))
            .child(line("P99", value(d.p99)))
            .child(div().h(px(1.)).bg(rgb(EDGE)).my_2())
            .when(!page.presentation_only(), |d| {
                d.child(line("布局节点", nodes.to_string()))
                    .child(line("绘制图元", primitives.to_string()))
            })
            .when(page.presentation_only(), |d| {
                d.child(line(
                    "窗口提交",
                    result.map_or(n, |r| r.presents).to_string(),
                ))
            })
            .when(page.includes(Page::List), |d| {
                let rows = live.map_or_else(
                    || result.map_or(0, |r| r.rows_built),
                    |run| run.rows_built(&self.workload),
                );
                d.child(line("虚拟列表构造行", rows.to_string()))
            })
            .when(page.includes(Page::FullList), |d| {
                let rows = live.map_or_else(
                    || result.map_or(0, |r| r.full_rows_built),
                    |run| run.full_rows_built(&self.workload),
                );
                d.child(line("全量列表构造行", rows.to_string()))
            })
            .when(page.includes(Page::World), |d| {
                let samples = live.map_or_else(
                    || result.map_or(0, |r| r.camera_samples),
                    |run| run.camera_samples(&self.workload),
                );
                d.child(line("相机采样", samples.to_string()))
            })
            .when(page == Page::Animation || page == Page::Combined, |d| {
                let samples = live.map_or_else(
                    || result.map_or(0, |r| r.changed_animation_samples),
                    metrics::Run::animation_samples,
                );
                d.child(line("动画变化帧", samples.to_string()))
            })
            .when(page == Page::Memory, |d| {
                d.child(line("图集条目", memory.atlas_live_keys.to_string()))
                    .child(line("内存采样", memory.memory_samples.to_string()))
                    .child(line("已替换图片", self.workload.replacements.to_string()))
            })
            .when(tall, |d| {
                d.when_some(memory.working_set_change(), |d, change| {
                    d.child(line("工作集变化", format!("{change:+.1} MiB")))
                })
                .when_some(result, |d, r| {
                    d.when(matches!(page, Page::Text | Page::Reflow), |d| {
                        d.child(line("布局 P95", format!("{} ms", value(r.layout_us.p95))))
                            .child(line("绘制 P95", format!("{} ms", value(r.paint_us.p95))))
                    })
                    .when(page == Page::World, |d| {
                        d.child(line(
                            "3D 准备 P95",
                            format!("{} ms", value(r.extension_us.p95)),
                        ))
                    })
                    .child(line(
                        "长帧数 / P99",
                        format!("{} / {} ms", r.late_intervals, value(r.interval_us.p99)),
                    ))
                    .when(r.dirty_to_submit_us.n > 0, |d| {
                        d.child(line("更新到提交 P95", format!("{} ms", value(r.dirty_to_submit_us.p95))))
                    })
                    .when(r.gpu_main_pass_us.n > 0, |d| {
                        d.child(line("GPU 主绘制 P95", format!("{} ms", value(r.gpu_main_pass_us.p95))))
                    })
                    .when(!page.includes(Page::List), |d| {
                        d.child(line(
                            "后端提交 P95",
                            format!("{} ms", value(r.backend_submit_us.p95)),
                        ))
                    })
                })
            })
            .child(div().flex_1())
            .child(line(
                if warming {
                    "预热进度"
                } else {
                    "采样进度"
                },
                progress_text,
            ))
            .child(
                div().w_full().h(px(4.)).rounded_full().bg(rgb(EDGE)).child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(rgb(ACCENT))
                        .w(relative((progress / target.max(1) as f64) as f32)),
                ),
            )
    }
}

fn status_color(status: &str) -> u32 {
    match status {
        "达标" | "采样中" => ACCENT,
        "超出预算" | "预热中" => 0xf5bd71,
        "无效" | "回退" => 0xff8585,
        _ => HINT,
    }
}

fn chart(costs: Vec<u64>, budget: f32) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let peak = costs.iter().copied().max().unwrap_or(1).max(1) as f32;
            let bar = bounds.size.width / 120.;
            for (i, cost) in costs.into_iter().enumerate() {
                let h = (bounds.size.height * (cost as f32 / peak)).max(px(1.));
                let origin = bounds.bottom_right() - point(bar * (i + 1) as f32, h);
                window.paint_quad(fill(
                    Bounds::new(origin, size(bar, h)),
                    rgb(if cost as f32 > budget {
                        0xffac70
                    } else {
                        ACCENT
                    }),
                ));
            }
        },
    )
    .h(px(48.))
    .w_full()
    .into_any_element()
}

impl Render for Lab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.schedule(window, cx);
        let refresh = window.refresh_interval(cx);
        let budget = refresh.map_or(f32::INFINITY, |duration| duration.as_secs_f32() * 1e6);
        let rate = refresh.map_or_else(
            || "刷新率未知".to_string(),
            |duration| {
                format!(
                    "{:.2} Hz    /    {:.2} ms",
                    1. / duration.as_secs_f64(),
                    budget / 1000.
                )
            },
        );
        let backend = self.hud_run().map_or_else(
            || {
                self.report.pages.last().map_or_else(
                    || self.config.backend.to_string(),
                    |r| r.backend().to_owned(),
                )
            },
            |r| r.snapshot.renderer_backend.to_string(),
        );
        let memory = self.hud_run()
            .map(|r| r.memory)
            .or_else(|| self.page.and_then(|p| self.report.get(p)).map(|r| r.memory));
        let issue = self.error.as_deref().or_else(|| {
            self.page
                .and_then(|p| self.report.get(p))
                .filter(|_| self.run.is_none())
                .and_then(|r| r.invalid.first().map(String::as_str))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .px_5()
            .bg(rgb(BG))
            .text_size(px(13.))
            .text_color(rgb(FG))
            .child(self.toolbar(cx))
            .child(self.tabs(cx))
            .child(div().h(px(18.)).flex_shrink_0())
            .child(if let Some(page) = self.page {
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .gap_3()
                    .child(
                        row()
                            .gap_4()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(19.))
                                    .child(page.title()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(rgb(HINT))
                                    .child(page.description()),
                            )
                            .child(
                                div()
                                    .text_color(rgb(page.color()))
                                    .child(self.workload.size_label(page, self.config.load)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .gap_3()
                            .child(panel().flex_1().min_w_0().when(self.error.is_none(), |d| {
                                d.child(self.workload.render(
                                    page,
                                    self.config.load,
                                    self.run.is_some(),
                                ))
                            }))
                            .child(self.inspector(
                                page,
                                window.viewport_size().height >= px(755.),
                                budget,
                            )),
                    )
            } else {
                self.overview(cx)
            })
            .child(
                row()
                    .h(px(42.))
                    .flex_shrink_0()
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(rgb(HINT))
                    .gap_5()
                    .child(format!("{backend}    /    VSync  {rate}"))
                    .child(if let Some(issue) = issue {
                        div().text_color(rgb(0xff8585)).child(issue.to_string())
                    } else if let Some(memory) = memory {
                        memory_bar(memory, window.viewport_size().width >= px(1120.))
                    } else {
                        div().child(format!(
                            "预热 {}  ·  采样 {} {}    /    动画和 3D 统计渲染线程耗时，其余场景统计前台构帧耗时",
                            self.config.timing.warmup,
                            self.config.timing.samples,
                            if self.config.timing.unit == Unit::Seconds { "秒" } else { "帧" }
                        ))
                    }),
            )
    }
}
