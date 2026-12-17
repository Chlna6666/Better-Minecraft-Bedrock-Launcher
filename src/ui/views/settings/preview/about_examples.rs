//! Isolated previews of the About dialogs. No sponsor requests, external links,
//! settings writes, or live dependency inspection are performed here.
use super::{Dialog, ScenarioShell, close, label, open};
use super::super::about::{
    dependency_row_contents, dependency_search_field, sponsor_empty, sponsor_retry, sponsor_support_link,
};
use crate::ui::components::{
    button::{self, command},
    dialog,
    icon::themed_icon,
    input::{InputEvent, InputState},
    modal,
    scroll::ScrollableElement as _,
    skeleton,
};
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::SettingsPageState;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::{rc::Rc, sync::OnceLock};

const SPONSORS: [(&str, u16); 15] = [
    ("松林", 168),
    ("旅人", 128),
    ("星野", 108),
    ("云杉", 98),
    ("晴川", 88),
    ("海风", 72),
    ("木舟", 60),
    ("北山", 48),
    ("伊洛", 36),
    ("纸鸢", 28),
    ("石桥", 20),
    ("月桂", 12),
    ("林间", 10),
    ("远山", 8),
    ("晨光", 5),
];
const PAGE_SIZE: usize = 12;
const SPONSOR_TILE_HEIGHT: f32 = 49.;

pub(super) fn render(
    c: &ThemeColors,
    backdrop: Hsla,
    choice: Dialog,
    step: usize,
    viewport_height: Pixels,
) -> AnyElement {
    let handle = modal::DismissHandle::new();
    let title_close = handle.clone();
    let done_close = handle.clone();
    let system = c.system_actions();
    let dependencies = choice.scene == 51;
    let title = if dependencies {
        label(super::SCENARIOS[choice.scene].key)
    } else {
        t!("AboutSection.sponsors.title")
    };
    let leading = if dependencies {
        Empty.into_any_element()
    } else {
        sponsor_support_link(c, "preview-sponsors-link")
        .on_click(|event, _, cx| {
            if event.standard_click() {
                crate::ui::components::toast::success(cx, t!("TopNav.preview_isolated"));
            }
        })
        .into_any_element()
    };
    let footer = dialog::actions(
        c,
        leading,
        button::primary_button(&system, "preview-about-done", t!("AgreementUi.done"))
            .h(px(34.))
            .min_w(px(76.))
            .on_click(move |event, _, cx| {
                if event.standard_click() {
                    done_close.dismiss(cx);
                }
            }),
    ).gap(px(12.));
    let placement = ScenarioShell::Wide;
    let card = placement
        .container(c)
        // The HTML uses 90dvh. A relative GPUI constraint would instead
        // subtract the outer backdrop's safe inset before taking 90%.
        .when(dependencies, |card| card.max_h(viewport_height * 0.90))
        .child(dialog::title_bar(c, title, move |cx| {
            title_close.dismiss(cx)
        }))
        .child(
            div()
                .id(("preview-about-body", choice.scene))
                .min_h(px(0.))
                .flex_shrink()
                .overflow_y_scrollbar()
                .pl(px(24.))
                .pr(px(if dependencies { 32. } else { 24. }))
                .pt(px(6.))
                .pb(px(if dependencies { 18. } else { 14. }))
                .child(if dependencies {
                    DependencyExample { colors: *c }.into_any_element()
                } else {
                    SponsorExample {
                        colors: *c,
                        choice,
                        step,
                    }
                    .into_any_element()
                }),
        )
        .child(footer);
    modal::dismissible_layer(card, backdrop, Rc::new(close), placement.options(handle))
}

#[derive(IntoElement)]
struct SponsorExample {
    colors: ThemeColors,
    choice: Dialog,
    step: usize,
}

impl RenderOnce for SponsorExample {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            colors: c,
            choice,
            step,
        } = self;
        let columns = if window.viewport_size().width <= px(760.) {
            2
        } else {
            3
        };
        match choice.scene {
            48 => sponsor_grid(
                columns,
                (0..PAGE_SIZE).map(|index| {
                    skeleton::skeleton_text(
                        format!("preview-sponsor-placeholder-{index}").into(),
                        div()
                            .h(px(SPONSOR_TILE_HEIGHT))
                            .w_full()
                            .rounded(px(10.))
                            .bg(c.surface),
                    )
                }),
            ),
            49 => sponsor_empty(&c, t!("AboutSection.sponsors.empty"), true),
            50 => {
                let retry = sponsor_retry(&c, "preview-sponsor-retry")
                    .on_click(move |event, _, cx| {
                        if !event.standard_click() {
                            return;
                        }
                        let loading = Dialog {
                            scene: 48,
                            ..choice
                        };
                        open(loading, 0, cx);
                        cx.spawn(async move |cx| {
                            Timer::after(std::time::Duration::from_millis(420)).await;
                            let _ = cx.update(|cx| {
                                if cx.global::<SettingsPageState>().preview_dialog
                                    == Some((loading, 0))
                                {
                                    open(
                                        Dialog {
                                            scene: 47,
                                            ..choice
                                        },
                                        0,
                                        cx,
                                    );
                                }
                            });
                        })
                        .detach();
                    });
                sponsor_empty(&c, t!("AboutSection.sponsors.error"), true).child(retry)
            }
            _ => {
                let page = step.min(SPONSORS.len().saturating_sub(1) / PAGE_SIZE);
                let start = page * PAGE_SIZE;
                let end = (start + PAGE_SIZE).min(SPONSORS.len());
                v_stack()
                    .w_full()
                    .min_w(px(0.))
                    .child(paragraph(&c, t!("TopNav.preview_isolated")))
                    .child(sponsor_grid(
                        columns,
                        SPONSORS[start..end]
                            .iter()
                            .enumerate()
                            .map(|(i, &(name, amount))| sponsor_tile(&c, start + i, name, amount)),
                    ))
                    .child(pager(&c, choice, page, start, end))
            }
        }
    }
}

fn paragraph(c: &ThemeColors, text: SharedString) -> Div {
    div()
        .text_size(px(13.))
        .line_height(px(22.75))
        .text_color(c.text_secondary)
        .child(text)
}

fn sponsor_grid(columns: usize, children: impl IntoIterator<Item = AnyElement>) -> Div {
    let mut children = children.into_iter();
    let rows = std::iter::from_fn(move || {
        let cells = children.by_ref().take(columns).collect::<Vec<_>>();
        if cells.is_empty() {
            return None;
        }
        let unused = columns - cells.len();
        Some(
            h_stack()
                .w_full()
                .gap(px(12.))
                .children(
                    cells
                        .into_iter()
                        .map(|cell| div().flex_1().min_w(px(0.)).child(cell)),
                )
                .children((0..unused).map(|_| div().flex_1().min_w(px(0.)))),
        )
    });
    v_stack().w_full().py(px(20.)).gap(px(12.)).children(rows)
}

fn sponsor_tile(c: &ThemeColors, i: usize, name: &'static str, amount: u16) -> AnyElement {
    // Bundled assets only, matching the same pixel-art anchor size in the HTML sample.
    let art = [
        "images/minecraft/Release.png",
        "images/minecraft/Preview.png",
        "images/minecraft/EducationEdition.png",
        "images/minecraft/EducationEditionPreview.png",
    ];
    h_stack()
        .min_h(px(SPONSOR_TILE_HEIGHT))
        .items_center()
        .gap(px(10.))
        .child(
            img(art[i % art.len()])
                .size(px(34.))
                .flex_none()
                .rounded(px(8.))
                .object_fit(ObjectFit::Contain),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(c.text_secondary)
                        .child(format!("¥ {amount}.00")),
                ),
        )
        .into_any_element()
}

fn pager(c: &ThemeColors, choice: Dialog, page: usize, start: usize, end: usize) -> Div {
    let button = |id, selected, caption: String, target| {
        command(c, id, false)
            .size(px(30.))
            .rounded(px(9.))
            .px(px(0.))
            .border_color(transparent_black())
            .when(selected, |this| {
                this.bg(c.accent_wash).text_color(c.accent_text)
            })
            .when(!selected, |this| this.bg(transparent_black()))
            .child(caption)
            .on_click(move |event, _, cx| {
                if event.standard_click() {
                    open(choice, target, cx);
                }
            })
    };
    h_stack()
        .w_full()
        .min_w(px(0.))
        .mt(px(10.))
        .pt(px(13.))
        .pb(px(5.))
        .border_t_1()
        .border_color(c.border)
        .items_center()
        .justify_between()
        .flex_wrap()
        .child(
            div()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(format!("{}–{} / {}", start + 1, end, SPONSORS.len())),
        )
        .child(
            h_stack()
                .items_center()
                .gap(px(5.))
                .child(button(
                    "preview-sponsor-prev",
                    false,
                    "‹".into(),
                    page.saturating_sub(1),
                ))
                .children((0..2).map(|i| {
                    button(
                        if i == 0 {
                            "preview-sponsor-page-one"
                        } else {
                            "preview-sponsor-page-two"
                        },
                        page == i,
                        (i + 1).to_string(),
                        i,
                    )
                }))
                .child(button(
                    "preview-sponsor-next",
                    false,
                    "›".into(),
                    (page + 1).min(1),
                )),
        )
}

fn empty(c: &ThemeColors, message: SharedString, action: Option<AnyElement>) -> Div {
    v_stack()
        .w_full()
        .items_center()
        .px(px(20.))
        .py(px(48.))
        .child(themed_icon(
            lucide_gpui::icon!(inbox),
            30.,
            c.text_secondary,
        ))
        .child(
            div()
                .py(px(9.))
                .text_size(px(13.))
                .line_height(px(22.75))
                .text_center()
                .text_color(c.text_secondary)
                .child(message),
        )
        .children(action)
}

type Dependency = [String; 5];

pub(super) fn dependency_count() -> usize { manifest_fixture().len() }

fn manifest_fixture() -> &'static [Dependency] {
    const HTML_DATA: &str =
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/preview/reference.js"));
    static FIXTURE: OnceLock<Vec<Dependency>> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        HTML_DATA
            .lines()
            .find_map(|line| line.strip_prefix("const dependencies="))
            .and_then(|json| serde_json::from_str(json.trim().trim_end_matches(';')).ok())
            .unwrap_or_default()
    })
}

fn matches_dependency(dep: &Dependency, query: &str) -> bool {
    dep.iter().any(|value| value.to_lowercase().contains(query))
}

struct DependencyInput {
    input: Entity<InputState>,
    _subscription: Subscription,
}

#[derive(IntoElement)]
struct DependencyExample {
    colors: ThemeColors,
}

impl RenderOnce for DependencyExample {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.colors;
        let parent_view = window.current_view();
        let state = window.use_keyed_state("preview-dependency-filter-state", cx, |window, cx| {
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_placeholder(t!("AboutSection.dependencies.search"), cx);
                input
            });
            let focus = input.read(cx).focus_handle(cx);
            window.on_next_frame(move |window, cx| {
                if cx
                    .global::<SettingsPageState>()
                    .preview_dialog
                    .is_some_and(|(choice, _)| choice.scene == 51)
                {
                    focus.focus(window, cx);
                }
            });
            let subscription = window.subscribe(&input, cx, move |_, event, _, cx| {
                if matches!(event, InputEvent::Change | InputEvent::Focus | InputEvent::Blur) {
                    cx.notify(parent_view);
                }
            });
            DependencyInput {
                input,
                _subscription: subscription,
            }
        });
        let input = state.read(cx).input.clone();
        let query = input.read(cx).value().trim().to_lowercase();
        let deps = manifest_fixture();
        let wide = window.viewport_size().width > px(760.);
        let hits = deps.iter().filter(|dep| matches_dependency(dep, &query));
        let count = deps.len();
        let font = t!("AboutSection.dependencies.system_default");
        let description = t!(
            "AboutSection.dependencies.summary", font = font.as_ref(), count = &count.to_string()
        );
        v_stack()
            .w_full()
            .min_w(px(0.))
            .child(paragraph(&c, description))
            .child(dependency_search_field(&c, &input))
            .children(hits.clone().enumerate().map(|(index, dep)| dependency_row(&c, index, dep, wide)))
            .when(hits.count() == 0, |panel| {
                panel.child(empty(&c, t!("Dock.no_matches"), None))
            })
    }
}

fn dependency_row(c: &ThemeColors, index: usize, dep: &Dependency, wide: bool) -> Div {
    let [name, version, license, url, source] = dep;
    dependency_row_contents(
        c, ("preview-dependency-source", index), name.clone().into(), version.clone().into(),
        license, source, url.starts_with("https://"), None, wide,
        |cx| { crate::ui::components::toast::success(cx, t!("TopNav.preview_isolated")); },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn about_examples_use_the_actual_static_preview_dataset() {
        assert_eq!(SPONSORS.len(), 15);
        let dependencies = manifest_fixture();
        assert!(dependencies.len() > 80);
        assert!(dependencies.iter().any(|dep| dep[0] == "gpui"));
        assert_eq!(
            dependencies
                .iter()
                .filter(|dep| matches_dependency(dep, "this-does-not-exist"))
                .count(),
            0
        );
    }
}
