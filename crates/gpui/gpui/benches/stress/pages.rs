use crate::world::World;
use anyhow::Result;
use gpui::{
    Animation, AnimationDirection, AnimationExt, AnimationProperty, AnimationSpec, AnyElement,
    Bounds, Div, FontWeight, PathBuilder, RenderImage, RepeatMode, ScrollHandle, SharedString,
    StyledText, UniformListScrollHandle, canvas, div, hsla,
    image::{Frame, Rgba, RgbaImage},
    img, point,
    prelude::*,
    px, quad, relative, rgb, size, uniform_list_each,
};
use serde::{Deserialize, Serialize};
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Page {
    Text,
    Reflow,
    Elements,
    List,
    #[serde(rename = "full-list")]
    FullList,
    Animation,
    Render,
    Images,
    #[serde(rename = "3d")]
    World,
    Mixed,
    Memory,
    Combined,
    #[serde(rename = "retained-text")]
    RetainedText,
    #[serde(rename = "retained-elements")]
    RetainedElements,
    #[serde(rename = "local-matrix")]
    LocalMatrix,
    #[serde(rename = "local-workspace")]
    LocalWorkspace,
    #[serde(rename = "local-terminal")]
    LocalTerminal,
    #[serde(rename = "local-siblings")]
    LocalSiblings,
    #[serde(rename = "local-blur")]
    LocalBlur,
    #[serde(rename = "blur-motion")]
    BlurMotion,
}

impl Page {
    pub const ALL: [Self; 12] = [
        Self::Text,
        Self::Reflow,
        Self::Elements,
        Self::List,
        Self::FullList,
        Self::Animation,
        Self::Render,
        Self::Images,
        Self::World,
        Self::Mixed,
        Self::Memory,
        Self::Combined,
    ];

    pub fn available() -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().chain([Self::RetainedText, Self::RetainedElements, Self::LocalMatrix, Self::LocalWorkspace, Self::LocalTerminal, Self::LocalSiblings, Self::LocalBlur, Self::BlurMotion])
    }

    pub fn retained(self) -> bool {
        matches!(self, Self::RetainedText | Self::RetainedElements | Self::LocalSiblings) || self.local()
    }

    pub(crate) fn local(self) -> bool {
        matches!(self, Self::LocalMatrix | Self::LocalWorkspace | Self::LocalTerminal)
    }

    pub(crate) fn blur(self) -> bool {
        matches!(self, Self::LocalBlur | Self::BlurMotion)
    }

    pub fn next(self) -> Option<Self> {
        Self::ALL.get(self as usize + 1).copied()
    }

    pub fn presentation_only(self) -> bool {
        matches!(self, Self::Animation | Self::World)
    }

    pub fn includes(self, workload: Self) -> bool {
        self == workload
            || (self == Self::Combined && workload != Self::Mixed && !workload.retained() && !workload.blur())
            || (self == Self::Mixed
                && matches!(
                    workload,
                    Self::List | Self::World | Self::Animation | Self::Text | Self::Render
                ))
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Reflow => "reflow",
            Self::Elements => "elements",
            Self::List => "list",
            Self::FullList => "full-list",
            Self::Animation => "animation",
            Self::Render => "render",
            Self::Images => "images",
            Self::World => "3d",
            Self::Mixed => "mixed",
            Self::Memory => "memory",
            Self::Combined => "combined",
            Self::RetainedText => "retained-text",
            Self::RetainedElements => "retained-elements",
            Self::LocalMatrix => "local-matrix",
            Self::LocalWorkspace => "local-workspace",
            Self::LocalTerminal => "local-terminal",
            Self::LocalSiblings => "local-siblings",
            Self::LocalBlur => "local-blur",
            Self::BlurMotion => "blur-motion",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Text => "文本更新",
            Self::Reflow => "段落重排",
            Self::Elements => "元素更新",
            Self::List => "虚拟列表",
            Self::FullList => "全量列表",
            Self::Animation => "动画",
            Self::Render => "2D 绘制",
            Self::Images => "图像",
            Self::World => "3D 世界",
            Self::Mixed => "综合场景",
            Self::Memory => "内存",
            Self::Combined => "联合压力",
            Self::RetainedText => "单处文本更新",
            Self::RetainedElements => "单元素更新",
            Self::LocalMatrix => "更新矩阵",
            Self::LocalWorkspace => "行情压测",
            Self::LocalTerminal => "稳定终端",
            Self::LocalSiblings => "同父级局部更新",
            Self::LocalBlur => "高斯模糊",
            Self::BlurMotion => "动态模糊",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Text => "多语言状态流、富文本与实时数值",
            Self::Reflow => "连续调整列宽，长段落换行与行数限制",
            Self::Elements => "区块网格的布局、颜色与交互状态更新",
            Self::List => "资源列表连续滚动、远距离跳转与行复用",
            Self::FullList => "不分页、不虚拟化，每帧构建全部资源行",
            Self::Animation => "独立图层的位移、缩放与透明度动画",
            Self::Render => "透明叠加、圆角图元与动态矢量路径",
            Self::Images => "切换资源包缩略图，复用纹理图集",
            Self::World => "原生 3D 方块岛、透明水层与环绕相机",
            Self::Mixed => "世界预览、资源列表、下载进度与动画并行",
            Self::Memory => "交替换入 96 和 256 像素图片，释放旧图并跟踪图集",
            Self::Combined => "九个区域同时更新，两种列表滚动并循环替换图片",
            Self::RetainedText => "非虚拟网格：每个更新仅改变一个标签的内容",
            Self::RetainedElements => "非虚拟网格：每个更新仅改变一个元素的填充与圆角",
            Self::LocalMatrix => "四区非虚拟树中的文本、颜色、布局与动画局部更新矩阵",
            Self::LocalWorkspace => "旧布局对照：仿真行情、双盘口、逐笔与图表",
            Self::LocalTerminal => "固定数字栏与独立滚动：验证实时行情不推挤相邻字段",
            Self::LocalSiblings => "真实单父容器：更新、替换、删除、重插、重排与尺寸变化",
            Self::LocalBlur => "背景与内容模糊：覆盖面积、σ 和局部变化位置",
            Self::BlurMotion => "前景、后景和一至四块独立模糊板并行动画；分离/重叠",
        }
    }

    pub fn color(self) -> u32 {
        match self {
            Self::Text | Self::Render | Self::Mixed | Self::Combined | Self::LocalWorkspace | Self::LocalTerminal => 0x57dec2,
            Self::Reflow | Self::List | Self::FullList | Self::World | Self::RetainedText => 0x84b9ff,
            Self::Memory | Self::Images | Self::Animation | Self::Elements | Self::RetainedElements | Self::LocalMatrix | Self::LocalSiblings | Self::LocalBlur | Self::BlurMotion => 0xc3a2ff,
        }
    }
}

const ROW_HEIGHT: f32 = 38.;
pub const FULL_ROWS: usize = 256;
const LABELS: [&str; 8] = [
    "主世界 · 地形",
    "Bedrock",
    "ネザー",
    "العالم",
    "资源包 📦",
    "오버월드",
    "Cafe\u{301} • UI",
    "地图导出",
];
const RESOURCES: [&str; 6] = [
    "青岚山谷",
    "松林车站",
    "霜雪群岛",
    "Aurora",
    "琥珀海岸",
    "石英峡湾",
];

#[derive(Default)]
pub struct Workload {
    pub rows: Rc<Cell<usize>>,
    pub cells: usize,
    pub quads: usize,
    tick: usize,
    scroll: UniformListScrollHandle,
    pub full_scroll: ScrollHandle,
    pub full_rows: Cell<usize>,
    world: Option<World>,
    images: Vec<Arc<RenderImage>>,
    pub replacements: usize,
    paragraphs: Vec<SharedString>,
    pub(crate) retained: Option<crate::retained::Grid>,
    pub(crate) local: Option<crate::local_updates::Workspace>,
    pub(crate) siblings: Option<crate::siblings::Workspace>,
    pub(crate) blur: Option<crate::local_blur::Blur>,
    pub(crate) motion: Option<crate::motion_blur::Workspace>,
}

impl Workload {
    pub fn new(page: Page, load: usize) -> Result<Self> {
        let mut work = Self {
            cells: 1024 * load,
            quads: 2048 * load,
            ..Self::default()
        };
        if page.includes(Page::World) {
            work.world = Some(World::new(load)?);
        }
        if page.includes(Page::Images) || page == Page::Memory {
            work.images = (0..96 * load).map(|i| thumbnail(i, 96)).collect();
        }
        if page.includes(Page::Reflow) {
            let article = [
                "蘑菇岛以北是积雪的针叶林，穿过村庄，沿着冰冻的河流可以到达古老的遗迹。生物群系与高度会影响植被、矿石和动物的分布。",
                "Bedrock Edition • Load the resource pack, inspect terrain and follow the river through the spruce forest. Check the preview before importing.",
                "材质包更新 🌲  Water • 反射与光照。白天与夜晚的切换会影响山谷中的阴影和雾气。カメラの位置を調整して、遠くの景色を確認します。",
                "تحديث الموارد في العالم • 1.21.80 • 南側の海岸に小さな港があり、北側の山々には雪が積もっています。Biome / Taiga",
            ];
            work.paragraphs = (0..(load + 1) * 6)
                .map(|i| format!("{:02}   {}", i + 1, article[i % article.len()].repeat(64)).into())
                .collect();
        }
        Ok(work)
    }

    pub(crate) fn mount_retained(&mut self, page: Page, load: usize, options: crate::local_updates::Options, siblings: crate::siblings::Options, blur: crate::local_blur::Options, motion: crate::motion_blur::Options, cx: &mut gpui::App) {
        if page.local() {
            self.local = Some(crate::local_updates::Workspace::new(options, load, matches!(page, Page::LocalWorkspace | Page::LocalTerminal), cx));
        } else if page == Page::LocalSiblings {
            self.siblings = Some(crate::siblings::Workspace::new(siblings, load, cx));
        } else if page.retained() {
            self.retained = Some(crate::retained::Grid::new(load, cx));
        } else if page == Page::LocalBlur {
            self.blur = Some(crate::local_blur::Blur::new(blur, load, cx));
        } else if page == Page::BlurMotion {
            self.motion = Some(crate::motion_blur::Workspace::new(motion, load, cx));
        }
    }

    pub fn advance(
        &mut self,
        page: Page,
        tick: usize,
        load: usize,
        first_sample: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<()> {
        self.tick = tick;
        if let Some(blur) = &mut self.blur { blur.advance(cx); }
        if let Some(grid) = &mut self.retained {
            grid.advance(page == Page::RetainedText, cx);
        }
        if page.includes(Page::Memory) && (first_sample || tick.is_multiple_of(4)) {
            // Alternate large and small textures in a bounded ring. A drop releases
            // our reference; the renderer retires tiles once retained scenes let go.
            let len = self.images.len();
            for _ in 0..2 * load {
                let slot = self.replacements % len;
                let edge = if (self.replacements / len).is_multiple_of(2) {
                    256
                } else {
                    96
                };
                let new = thumbnail(len + self.replacements, edge);
                window.drop_image(std::mem::replace(&mut self.images[slot], new))?;
                self.replacements += 1;
            }
        }
        if page.includes(Page::List) {
            // Scroll smoothly between jumps across the data set. Leave space for a full viewport.
            let row = ((tick / 72) * 17389 + tick / 2) % (100_000 * load - 100);
            self.scroll.base_handle().set_offset(point(
                px(0.),
                px(-(row as f32 + (tick % 2) as f32 * 0.5) * ROW_HEIGHT),
            ));
        }
        if page.includes(Page::FullList) {
            let row = (tick + (tick / 72) * 83) % (FULL_ROWS * load - 40);
            self.full_scroll
                .set_offset(point(px(0.), px(-(row as f32) * ROW_HEIGHT)));
        }
        Ok(())
    }

    pub fn scroll_y(&self) -> f32 {
        self.scroll.base_handle().offset().y.into()
    }
    pub fn camera_samples(&self) -> usize {
        self.world.as_ref().map_or(0, World::samples)
    }

    pub fn size_label(&self, page: Page, load: usize) -> String {
        match page {
            Page::Text => format!("{} 个动态标签", 20 * load * 3),
            Page::Reflow => format!("{} 个长段落", self.paragraphs.len()),
            Page::Elements => format!("{} 个元素", self.cells),
            Page::List => format!("{} 万行", 10 * load),
            Page::FullList => format!("{} 行全部构建", FULL_ROWS * load),
            Page::RetainedText | Page::RetainedElements => format!("{} 单元保持挂载 · 每次更新 1 个", self.cells),
            Page::LocalMatrix | Page::LocalWorkspace | Page::LocalTerminal => format!("{} 个真实行 · 四个区域", self.cells),
            Page::LocalSiblings => format!("单父 · {} 个真实子视图", self.cells),
            Page::LocalBlur => format!("{} 个背景图元 · 局部铺叠", 32 * load),
            Page::BlurMotion => format!("{} 后景 + {} 前景图元 · 独立移动模糊板", 112 * load, 28 * load),
            Page::Animation => format!("{} 个动画图层", 192 * load),
            Page::Render => format!("{} 个图元 + {} 条路径", self.quads, 12 * load),
            Page::Images => format!("{} 张缩略图", self.images.len()),
            Page::Memory => format!(
                "{} 张图片  ·  已替换 {} 张",
                self.images.len(),
                self.replacements
            ),
            Page::World | Page::Mixed => format!(
                "{} 个 3D 实例",
                self.world.as_ref().map_or(0, World::instances)
            ),
            Page::Combined => format!(
                "{} 个元素  ·  {} 个图元  ·  {} 个 3D 实例",
                self.cells,
                self.quads,
                self.world.as_ref().map_or(0, World::instances)
            ),
        }
    }

    pub fn render(&self, page: Page, load: usize, running: bool) -> AnyElement {
        match page {
            Page::Text => self.text(20, load * 3, false).into_any_element(),
            Page::Reflow => self.reflow(false).into_any_element(),
            Page::Elements => self.elements(load, false).into_any_element(),
            Page::List => self.list(load, false),
            Page::FullList => self.full_list(load, false),
            Page::RetainedText | Page::RetainedElements => self.retained.as_ref().expect("mounted retained grid").render().into_any_element(),
            Page::LocalMatrix | Page::LocalWorkspace | Page::LocalTerminal => self.local.as_ref().expect("mounted local workspace").render().into_any_element(),
            Page::LocalSiblings => div().size_full().overflow_hidden().child(self.siblings.as_ref().expect("mounted sibling workspace").render()).into_any_element(),
            Page::LocalBlur => self.blur.as_ref().expect("mounted blur").render().into_any_element(),
            Page::BlurMotion => self.motion.as_ref().expect("mounted animated blur").render().into_any_element(),
            Page::Animation => animation(8, 24 * load, running, false).into_any_element(),
            Page::Render => ribbons(self.tick, self.quads, 12 * load),
            Page::Images | Page::Memory => self.images(load).into_any_element(),
            Page::World => self.world_view(running),
            Page::Combined => self.combined(load, running),
            Page::Mixed => div()
                .size_full()
                .flex()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .overflow_hidden()
                                .child(self.world_view(running)),
                        )
                        .child(
                            div()
                                .h(relative(0.19))
                                .child(ribbons(self.tick, self.quads / 4, 4)),
                        )
                        .child(div().h(relative(0.18)).child(self.text(4, 2, false))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w(relative(0.44))
                        .gap_2()
                        .child(div().h(relative(0.18)).child(animation(
                            2,
                            16 * load,
                            running,
                            false,
                        )))
                        .child(div().flex_1().min_h_0().child(self.list(load, true))),
                )
                .into_any_element(),
        }
    }

    fn combined(&self, load: usize, running: bool) -> AnyElement {
        // All nine trees stay mounted and visible. Only the tile geometry changes;
        // the workloads keep their standalone counts, scroll handles and revisions.
        let tile =
            |page: Page, content: AnyElement| {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(rgb(0x101822))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .px_2()
                            .h(px(22.))
                            .flex_shrink_0()
                            .bg(rgb(0x1b2735))
                            .text_size(px(11.))
                            .child(div().text_color(rgb(page.color())).child(
                                if page == Page::Images {
                                    "图像与内存"
                                } else {
                                    page.title()
                                },
                            ))
                            .child(
                                div()
                                    .text_color(rgb(0x9aadc0))
                                    .child(self.size_label(page, load)),
                            ),
                    )
                    .child(div().flex_1().min_h_0().overflow_hidden().child(content))
            };
        let columns = [
            [
                tile(Page::Text, self.text(12, 5 * load, true).into_any_element()),
                tile(Page::Reflow, self.reflow(true).into_any_element()),
                tile(Page::Elements, self.elements(load, true).into_any_element()),
            ],
            [
                tile(Page::World, self.world_view(running)),
                tile(Page::Images, self.images(load).into_any_element()),
                tile(Page::Render, ribbons(self.tick, self.quads, 12 * load)),
            ],
            [
                tile(Page::List, self.list(load, true)),
                tile(Page::FullList, self.full_list(load, true)),
                tile(
                    Page::Animation,
                    animation(8, 24 * load, running, true).into_any_element(),
                ),
            ],
        ];
        div()
            .size_full()
            .flex()
            .gap_1()
            .children(columns.map(|tiles| {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .children(tiles)
            }))
            .into_any_element()
    }

    fn world_view(&self, running: bool) -> AnyElement {
        self.world
            .as_ref()
            .expect("3D workload")
            .element(running)
            .into_any_element()
    }

    fn text(&self, rows: usize, cols: usize, compact: bool) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .p_2()
            .children((0..rows).map(|y| {
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_h_0()
                    .when(y % 2 == 0, |row| row.bg(rgb(0x17212c)))
                    .children((0..cols).map(|x| {
                        let i = y * cols + x;
                        let label = LABELS[i % LABELS.len()];
                        let value = (self.tick * (i % 13 + 1) + i * 391) % 10000;
                        let (text, name, number) = if compact {
                            (format!("{value:04}   {label}"), 7..7 + label.len(), 0..4)
                        } else {
                            let start = label.len() + 3;
                            (
                                format!("{label}   {value:04}"),
                                0..label.len(),
                                start..start + 4,
                            )
                        };
                        let mut highlights = [
                            (name, FontWeight::MEDIUM.into()),
                            (
                                number,
                                rgb(if value < 8000 { 0x69e0c4 } else { 0xffc078 }).into(),
                            ),
                        ];
                        if compact {
                            highlights.swap(0, 1);
                        }
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_1()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_size(px(if cols > 6 { 10. } else { 12. }))
                            .when(compact, |d| {
                                d.text_size(px(10.)).line_height(px(11.)).px(px(2.))
                            })
                            .child(StyledText::new(text).with_highlights(highlights))
                    }))
            }))
    }

    fn reflow(&self, compact: bool) -> Div {
        let cols = self.paragraphs.len() / 6;
        let delta = 0.32 * (self.tick as f32 * 0.047).sin();
        div()
            .size_full()
            .flex()
            .p_2()
            .children(
                self.paragraphs
                    .chunks(6)
                    .enumerate()
                    .map(|(i, paragraphs)| {
                        let factor = if i == 0 {
                            1. + delta
                        } else {
                            1. - delta / (cols - 1) as f32
                        };
                        div()
                            .flex()
                            .flex_col()
                            .w(relative(factor / cols as f32))
                            .min_w_0()
                            .px_2()
                            .children(paragraphs.iter().enumerate().map(|(j, text)| {
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .pt_2()
                                    .overflow_hidden()
                                    .text_size(px(13.))
                                    .line_height(px(19.))
                                    .when(compact, |d| {
                                        d.pt_0().text_size(px(10.)).line_height(px(12.))
                                    })
                                    .text_color(rgb(if j % 2 == 0 { 0x99c6fa } else { 0xc3cfdc }))
                                    .line_clamp(if j % 3 == 0 { 1 } else { 3 })
                                    .child(text.clone())
                            }))
                    }),
            )
    }

    fn elements(&self, load: usize, compact: bool) -> Div {
        let cols = if load == 1 { 32 } else { 64 };
        let t = self.tick as f32 * 0.057;
        let gap = px(if compact { 0.5 } else { 2. });
        div()
            .size_full()
            .flex()
            .flex_col()
            .p_3()
            .gap(gap)
            .when(compact, |d| d.p_1())
            .children((0..self.cells / cols).map(|y| {
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(gap)
                    .children((0..cols).map(|x| {
                        let i = y * cols + x;
                        let v = ((x as f32 * 0.16 + t).sin()
                            + (y as f32 * 0.28 - t).cos()
                            + ((x + y) as f32 * 0.31 + t).sin())
                            / 3.;
                        div()
                            .id(("cell", i))
                            .flex_1()
                            .min_w_0()
                            .rounded(px(2.))
                            .mt(if (i + self.tick) % 9 == 0 {
                                gap
                            } else {
                                px(0.)
                            })
                            .bg(hsla(0.61 - 0.16 * v, 0.69, 0.37 + v * 0.28, 1.))
                            .hover(|cell| cell.bg(rgb(0xe9fffc)))
                    }))
            }))
    }

    fn list(&self, load: usize, compact: bool) -> AnyElement {
        let rows = self.rows.clone();
        let tick = self.tick;
        let revision = move |i: usize| if i % 5 == 0 { tick as u64 } else { 0 };
        uniform_list_each("resources", 100_000 * load, move |i, _, _| {
            rows.set(rows.get() + 1);
            Self::resource_row(i, revision(i) as usize, compact)
        })
        .track_scroll(self.scroll.clone())
        .with_item_height(px(ROW_HEIGHT))
        .with_row_revision(revision)
        .size_full()
        .into_any_element()
    }

    fn full_list(&self, load: usize, compact: bool) -> AnyElement {
        let count = FULL_ROWS * load;
        self.full_rows.set(self.full_rows.get() + count);
        div()
            .id("full-resources")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.full_scroll)
            .children(
                (0..count).map(|i| {
                    Self::resource_row(i, if i % 5 == 0 { self.tick } else { 0 }, compact)
                }),
            )
            .into_any_element()
    }

    fn resource_row(i: usize, revision: usize, compact: bool) -> Div {
        let progress = ((i * 37 + revision) % 101) as f32 / 100.;
        div()
            .h(px(ROW_HEIGHT))
            .flex_shrink_0()
            .w_full()
            .px_3()
            .gap_3()
            .flex()
            .items_center()
            .text_size(px(12.))
            .whitespace_nowrap()
            .when(i % 2 == 0, |d| d.bg(rgb(0x18222e)))
            .child(
                div()
                    .w(px(48.))
                    .text_color(rgb(0x95a6bb))
                    .child(format!("{i:06}")),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(RESOURCES[i % RESOURCES.len()]),
            )
            .when(!compact, |d| {
                d.child(div().w(relative(0.24)).child(format!(
                    "Bedrock  1.{}.{}",
                    18 + i % 5,
                    i % 100
                )))
                .child(div().w(px(84.)).child(format!("{} MB", 8 + i % 240)))
            })
            .child(
                div()
                    .w(relative(0.19))
                    .h(px(5.))
                    .rounded_full()
                    .bg(rgb(0x2c3b4a))
                    .child(
                        div()
                            .rounded_full()
                            .h_full()
                            .w(relative(progress))
                            .bg(rgb(if i % 5 == 0 { 0x58e0bc } else { 0x649be6 })),
                    ),
            )
            .child(
                div()
                    .w(px(36.))
                    .text_right()
                    .child(format!("{:.0}%", progress * 100.)),
            )
    }

    fn images(&self, load: usize) -> Div {
        let cols = if load == 1 { 12 } else { 24 };
        div().flex().flex_col().size_full().p_2().gap_1().children(
            (0..self.images.len() / cols).map(|y| {
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .children((0..cols).map(|x| {
                        let index =
                            (y * cols + x + self.tick / 3 * (1 + y % 3)) % self.images.len();
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .rounded(px(4.))
                            .overflow_hidden()
                            .child(
                                img(self.images[index].clone())
                                    .size_full()
                                    .object_fit(gpui::ObjectFit::Cover),
                            )
                    }))
            }),
        )
    }
}

fn animation(rows: usize, cols: usize, running: bool, compact: bool) -> Div {
    let travel = px(if compact { 5. } else { 14. });
    let extent = if compact { 185. } else { 560. };
    div()
        .size_full()
        .flex()
        .flex_col()
        .py_3()
        .overflow_hidden()
        .children((0..rows).map(|y| {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .children((0..cols).map(|x| {
                    let dot = div()
                        .size(px((extent / cols as f32).min(16.)))
                        .rounded_full()
                        .bg(hsla(0.45 + 0.28 * x as f32 / cols as f32, 0.76, 0.68, 1.));
                    let item = if running {
                        let spec = AnimationSpec::new(Duration::from_millis(750 + 45 * y as u64))
                            .delay(Duration::from_millis(((x * 31 + y * 47) % 650) as u64))
                            .repeat(RepeatMode::Forever)
                            .direction(AnimationDirection::Alternate);
                        let property = match y % 4 {
                            1 => AnimationProperty::opacity(0.12, 1.),
                            3 => AnimationProperty::uniform_scale(0.28, 1.2),
                            _ => AnimationProperty::translation(
                                point(px(0.), -travel),
                                point(px(0.), travel),
                            ),
                        };
                        dot.with_visual_animation(
                            SharedString::from(format!("dot-{y}-{x}")),
                            Animation::from_spec(spec).with_property(property),
                        )
                        .expect("one visual property per dot")
                        .into_any_element()
                    } else {
                        dot.into_any_element()
                    };
                    div().flex_1().min_w_0().flex().justify_center().child(item)
                }))
        }))
}

fn ribbons(tick: usize, count: usize, paths: usize) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let t = tick as f32 * 0.025;
            let pos = |x: f32, y: f32| {
                bounds.origin + point(bounds.size.width * x, bounds.size.height * y)
            };
            let wave = |u: f32, v: f32| {
                0.5 + 0.16 * (u * 7. + v * 4. + t).sin()
                    + 0.14 * (u * 11. - v * 6. - t).cos()
                    + (v - 0.5) * 0.32
            };
            for i in 0..count {
                let u = (i % 128) as f32 / 128.;
                let v = (i / 128) as f32 / (count / 128) as f32;
                let s = px(3. + 8. * (u * 9. + t + v).cos().abs());
                let origin = pos(0.02 + u * 0.96, wave(u, v)) - point(s * 0.5, s * 0.5);
                window.paint_quad(quad(
                    Bounds::new(origin, size(s, s)),
                    s * 0.42,
                    hsla(0.43 + v * 0.31, 0.87, 0.6, 0.42),
                    px(0.),
                    gpui::transparent_black(),
                    Default::default(),
                ));
            }
            for i in 0..paths {
                let v = i as f32 / paths as f32;
                let mut path = PathBuilder::stroke(px(1.));
                path.move_to(pos(0., wave(0., v)));
                for j in 1..=160 {
                    let u = j as f32 / 160.;
                    path.line_to(pos(u, wave(u, v)));
                }
                window.paint_path(
                    path.build().expect("finite ribbon path"),
                    hsla(0.43 + v * 0.31, 0.84, 0.76, 0.62),
                );
            }
        },
    )
    .size_full()
    .into_any_element()
}

// Generate the pixel art before scaling so the churn test measures image
// storage and uploads without evaluating trigonometry per output pixel.
fn thumbnail(i: usize, edge: u32) -> Arc<RenderImage> {
    let scale = edge / 32;
    let art = RgbaImage::from_fn(32, 32, |x, y| {
        let (x, y) = (x as i32, y as i32);
        let seed = i as i32;
        let sky = [
            [104, 190, 215],
            [161, 151, 232],
            [254, 161, 113],
            [84, 141, 192],
        ][i % 4];
        let h = 15 + (4. * (x as f32 * 0.21 + i as f32).sin()) as i32 + (x * seed % 5) / 2;
        let c = if y >= h + 6 {
            [24, 48, 65]
        } else if y >= h + 2 {
            [42, 87, 91]
        } else if y >= h {
            [120, 200, 148]
        } else if (x - 6 - seed % 20).pow(2) + (y - 7).pow(2) < 14 {
            [255, 242, 197]
        } else {
            sky
        };
        Rgba([c[0], c[1], c[2], 255])
    });
    let picture = RgbaImage::from_fn(edge, edge, |x, y| *art.get_pixel(x / scale, y / scale));
    Arc::new(RenderImage::from_rgba_frames(vec![Frame::new(picture)]))
}
