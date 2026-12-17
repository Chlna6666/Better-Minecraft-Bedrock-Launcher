use crate::ui::components::{
    button, dialog, icon::themed_icon, modal, scroll::ScrollableElement as _, skeleton,
    tooltip::Tooltip,
};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{AboutSponsorEntry, SettingsPageState};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::{path::PathBuf, rc::Rc};

const SPONSOR_AVATAR_SIZE: f32 = 34.;
const SPONSOR_TILE_HEIGHT: f32 = 49.;
const SPONSOR_GRID_GAP: f32 = 12.;
const SPONSOR_MODAL_WIDTH: f32 = 650.;

fn sponsor_columns(width: Pixels) -> usize {
    if width < px(420.) {
        1
    } else if width <= px(760.) {
        2
    } else {
        3
    }
}

fn sponsor_placeholders(viewport: Size<Pixels>, page_size: usize) -> usize {
    // Body top/bottom, outer header/footer and grid spacing are shared with
    // the real rows. Never instantiate a page of offscreen placeholders.
    let body_height = f32::from(viewport.height) * 0.90 - 175.;
    let rows = (((body_height + SPONSOR_GRID_GAP) / (SPONSOR_TILE_HEIGHT + SPONSOR_GRID_GAP))
        .floor() as usize)
        .max(1);
    (rows * sponsor_columns(viewport.width)).min(page_size)
}

pub(super) fn open_sponsors_modal(cx: &mut App) {
    let should_load = cx.update_global(|state: &mut SettingsPageState, _cx| {
        state.about_sponsors_open = true;
        state.about_sponsors_page = 0;
        state.about_sponsors_page_size = 12;
        state.about_sponsors_error = None;
        !state.about_sponsors_loading
    });

    if should_load {
        spawn_load_sponsors(cx);
    }
}

pub(super) fn render_sponsors_modal(
    colors: &ThemeColors,
    _i18n: &I18n,
    settings: &SettingsPageState,
) -> AnyElement {
    let handle = modal::DismissHandle::new();
    let dismiss = handle.clone();
    let done = handle.clone();
    let system = colors.system_actions();
    let card = dialog::container(colors, px(SPONSOR_MODAL_WIDTH))
        .id("sponsor-dialog")
        .debug_selector(|| "sponsor-dialog".to_string())
        .child(dialog::title_bar(
            colors,
            t!("AboutSection.sponsors.title"),
            move |cx| {
                dismiss.dismiss(cx);
            },
        ))
        .child(SponsorBody {
            colors: *colors,
            data: settings.about_sponsors.clone(),
            page_size: settings.about_sponsors_page_size.max(1),
            page: settings.about_sponsors_page,
            loading: settings.about_sponsors_loading,
            error: settings.about_sponsors_error.clone(),
        })
        .child(dialog::actions(
            colors,
            sponsor_support_link(colors, "sponsor-support")
            .on_click(|event, _, cx| {
                if event.standard_click() {
                    cx.open_url(super::SUPPORT);
                }
            }),
            button::primary_button(&system, "sponsor-done", t!("AgreementUi.done"))
                .h(px(34.))
                .min_w(px(76.))
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        done.dismiss(cx);
                    }
                }),
        ).gap(px(12.)));
    modal::dismissible_layer(
        card,
        colors.backdrop,
        Rc::new(close_sponsors_modal),
        modal::DismissOptions::default().with_handle(handle),
    )
}

fn close_sponsors_modal(cx: &mut App) {
    let _ = cx.update_global(|state: &mut SettingsPageState, _cx| {
        state.about_sponsors_req_id = state.about_sponsors_req_id.saturating_add(1);
        state.about_sponsors_open = false;
        state.about_sponsors_loading = false;
        state.about_sponsors_page = 0;
        state.about_sponsors_error = None;
    });
}

fn spawn_load_sponsors(cx: &mut App) {
    let (request_id, cold) = cx.update_global(|state: &mut SettingsPageState, _cx| {
        state.about_sponsors_req_id = state.about_sponsors_req_id.saturating_add(1);
        state.about_sponsors_loading = true;
        state.about_sponsors_error = None;
        (state.about_sponsors_req_id, state.about_sponsors.is_empty())
    });

    let load_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        if cold {
            crate::tasks::runtime::blocking::run_io(crate::core::sponsors::clear_avatar_cache)
                .await
                .map_err(anyhow::Error::msg)?
                .map_err(anyhow::Error::from)?;
        }
        crate::core::sponsors::load_sponsors()
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let result = load_task.await;
        let (list, error) = match result {
            Ok(records) => (sponsor_records_to_state(records), None),
            Err(error) => (Vec::new(), Some(SharedString::from(error.to_string()))),
        };

        let _ = cx.update_global(|state: &mut SettingsPageState, _cx| {
            if state.about_sponsors_req_id != request_id {
                return;
            }

            state.about_sponsors_loading = false;
            state.about_sponsors_error = error;

            if state.about_sponsors_error.is_none() {
                state.about_sponsors = list.into();
                let max_page = state
                    .about_sponsors
                    .len()
                    .saturating_sub(1)
                    .saturating_div(state.about_sponsors_page_size.max(1));
                state.about_sponsors_page = state.about_sponsors_page.min(max_page);
            }
        });
    })
    .detach();
}

fn sponsor_records_to_state(
    records: Vec<crate::core::sponsors::SponsorRecord>,
) -> Vec<AboutSponsorEntry> {
    records
        .into_iter()
        .map(|record| AboutSponsorEntry {
            user_id: SharedString::from(record.user_id),
            name: SharedString::from(record.name),
            avatar_url: SharedString::from(record.avatar_path),
            all_sum_amount: SharedString::from(record.total_amount),
        })
        .collect()
}

#[derive(IntoElement)]
struct SponsorBody {
    colors: ThemeColors,
    data: Rc<[AboutSponsorEntry]>,
    page: usize,
    page_size: usize,
    loading: bool,
    error: Option<SharedString>,
}

impl RenderOnce for SponsorBody {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let c = &self.colors;
        let viewport = window.viewport_size();
        let cols = sponsor_columns(viewport.width);
        let total = self.data.len();
        let last = total.saturating_sub(1) / self.page_size;
        let page = self.page.min(last);
        let start = page * self.page_size;
        let end = (start + self.page_size).min(total);
        let mut body = div()
            .id("about-sponsors-body")
            .flex_shrink()
            .min_h(px(0.))
            .overflow_y_scrollbar()
            .px(px(if viewport.width <= px(760.) { 16. } else { 24. }))
            .pt(px(6.))
            .pb(px(if viewport.width <= px(760.) { 9. } else { 13. }))
            .flex()
            .flex_col();

        if self.loading && total == 0 {
            let count = sponsor_placeholders(viewport, self.page_size);
            return body.child(skeleton::skeleton_text(
                "sponsor-grid-loading".into(),
                sponsor_grid(
                    cols,
                    (0..count).map(|_| {
                        div()
                            .h(px(SPONSOR_TILE_HEIGHT))
                            .w_full()
                            .rounded(px(10.))
                            .bg(c.surface)
                            .into_any_element()
                    }),
                ),
            ));
        }
        if let Some(error) = self.error {
            let retry = sponsor_retry(c, "retry-sponsors")
                .on_click(|event, _, cx| {
                    if event.standard_click() {
                        spawn_load_sponsors(cx);
                    }
                });
            body = body.child(
                sponsor_empty(c, t!("AboutSection.sponsors.error"), total == 0)
                    .child(Tooltip::new(error).attach(retry)),
            );
            if total == 0 {
                return body;
            }
        }
        if total == 0 {
            return body.child(sponsor_empty(c, t!("AboutSection.sponsors.empty"), true));
        }
        body.child(
            div()
                .text_size(px(13.))
                .line_height(px(22.75))
                .text_color(c.text_secondary)
                .child(t!("AboutSection.thanks.support")),
        )
        .child(sponsor_grid(
            cols,
            self.data[start..end].iter().map(|item| {
                h_stack()
                    .h(px(SPONSOR_TILE_HEIGHT))
                    .min_w(px(0.))
                    .items_center()
                    .gap(px(10.))
                    .child(sponsor_avatar(c, item))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(14.))
                            .text_color(c.text_primary)
                            .truncate()
                            .child(item.name.clone()),
                    )
                    .into_any_element()
            }),
        ))
        .child(sponsor_pager(c, page, last, start, end, total))
    }
}

pub(in crate::ui::views::settings) fn sponsor_support_link(
    colors: &ThemeColors,
    id: &'static str,
) -> Stateful<Div> {
    let ink = colors.system_actions().accent_text;
    div().id(id).h(px(34.)).flex_none().flex().items_center().gap(px(4.))
        .text_size(px(13.)).text_color(ink).cursor_pointer().tab_index(0)
        .hover(|style| style.underline())
        .focus_visible(|style| style.underline())
        .child(t!("AboutSection.sponsors.support_link"))
        .child(themed_icon(lucide_gpui::icon!(arrow_up_right), 14., ink))
}

pub(in crate::ui::views::settings) fn sponsor_retry(
    colors: &ThemeColors,
    id: &'static str,
) -> Stateful<Div> {
    button::command(colors, id, false)
        .h(px(36.)).min_w(px(81.)).px(px(15.))
        .text_color(colors.text_secondary)
        .child(themed_icon(lucide_gpui::icon!(refresh_cw), 15., colors.text_secondary))
        .child(t!("common.retry"))
}

pub(in crate::ui::views::settings) fn sponsor_empty(
    c: &ThemeColors, message: SharedString, full: bool,
) -> Div {
    v_stack()
        .w_full()
        .items_center()
        .px(px(20.))
        .py(px(if full { 48. } else { 12. }))
        .child(themed_icon(
            lucide_gpui::icon!(box),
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
}

fn sponsor_pager(
    c: &ThemeColors,
    page: usize,
    last: usize,
    start: usize,
    end: usize,
    total: usize,
) -> Div {
    let mut numbers = [0, page.saturating_sub(1), page, (page + 1).min(last), last];
    numbers.sort_unstable();
    let page_button =
        |id: ElementId, label: String, target: usize, selected: bool, enabled: bool| {
            button::command(c, id.clone(), false)
                .debug_selector(move || id.to_string())
                .when(!enabled, |b| b.opacity(0.45))
                .size(px(30.))
                .rounded(px(9.))
                .px(px(0.))
                .border_color(transparent_black())
                .when(selected, |b| b.bg(c.accent_wash).text_color(c.accent_text))
                .when(!selected, |b| b.bg(transparent_black()))
                .child(label)
                .when(enabled, |b| {
                    b.on_click(move |event, _, cx| {
                        if event.standard_click() {
                            cx.update_global(|s: &mut SettingsPageState, _| {
                                s.about_sponsors_page = target
                            });
                        }
                    })
                })
        };
    let mut controls = h_stack().items_center().gap(px(5.)).child(page_button(
        "sponsor-prev".into(),
        "‹".into(),
        page.saturating_sub(1),
        false,
        page != 0,
    ));
    let mut prior = None;
    for number in numbers {
        if prior == Some(number) {
            continue;
        }
        if prior.is_some_and(|prev| number > prev + 1) {
            controls = controls.child(div().text_color(c.text_secondary).child("…"));
        }
        controls = controls.child(page_button(
            ("sponsor-page", number).into(),
            (number + 1).to_string(),
            number,
            page == number,
            true,
        ));
        prior = Some(number);
    }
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
                .child(format!("{}–{} / {}", start + 1, end, total)),
        )
        .child(controls.child(page_button(
            "sponsor-next".into(),
            "›".into(),
            (page + 1).min(last),
            false,
            page < last,
        )))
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
                .gap(px(SPONSOR_GRID_GAP))
                .children(
                    cells
                        .into_iter()
                        .map(|cell| div().flex_1().min_w(px(0.)).child(cell)),
                )
                .children((0..unused).map(|_| div().flex_1().min_w(px(0.)))),
        )
    });
    v_stack()
        .w_full()
        .py(px(20.))
        .gap(px(SPONSOR_GRID_GAP))
        .children(rows)
}

fn sponsor_avatar(colors: &ThemeColors, item: &AboutSponsorEntry) -> Div {
    let radius = px(8.);

    let base = div()
        .w(px(SPONSOR_AVATAR_SIZE))
        .h(px(SPONSOR_AVATAR_SIZE))
        .rounded(radius)
        .overflow_hidden()
        .flex_none();

    if item.avatar_url.as_ref().is_empty() {
        return base.bg(colors.surface);
    }

    // SponsorRecord only exposes a non-empty avatar path after the async loader has verified an
    // existing file or completed tokio::fs::write. Rechecking metadata here would perform one
    // synchronous filesystem query per visible card on every modal render.
    let avatar_path = PathBuf::from(item.avatar_url.as_ref());

    base.child(
        img(avatar_path)
            .w(px(SPONSOR_AVATAR_SIZE))
            .h(px(SPONSOR_AVATAR_SIZE))
            .rounded(radius),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn sponsor_placeholders_follow_available_rows_and_columns() {
        assert_eq!(sponsor_placeholders(size(px(1069.), px(660.)), 12), 12);
        assert_eq!(sponsor_placeholders(size(px(760.), px(660.)), 12), 12);
        assert!(sponsor_placeholders(size(px(340.), px(660.)), 12) < 12);
        assert!(sponsor_placeholders(size(px(1069.), px(260.)), 12) < 12);
    }
    struct SponsorProbe;

    impl Render for SponsorProbe {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let state = cx.global::<SettingsPageState>();
            let body = state.about_sponsors_open.then(|| {
                render_sponsors_modal(&ThemeColors::new(0., None), cx.global::<I18n>(), state)
            });
            div().size_full().children(body)
        }
    }

    #[gpui::test]
    fn sponsor_dialog_empty_and_pagination_use_production_controls(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(SettingsPageState {
                about_sponsors_open: true,
                about_sponsors_page_size: 12,
                ..Default::default()
            });
        });
        let (_, mut visual) = cx.add_window_view(|_, cx| {
            cx.observe_global::<SettingsPageState>(|_, cx| cx.notify())
                .detach();
            SponsorProbe
        });
        visual.simulate_resize(size(px(1069.), px(660.)));
        visual.run_until_parked();
        let empty = visual.debug_bounds("sponsor-dialog").expect("empty dialog");
        assert_eq!(empty.size.width, px(650.));
        assert!(empty.size.height >= px(308.) && empty.size.height <= px(320.));
        assert!(visual.debug_bounds("sponsor-next").is_none());
        visual.update(|_, cx| {
            cx.update_global(|s: &mut SettingsPageState, _| {
                s.about_sponsors = (0..15)
                    .map(|i| AboutSponsorEntry {
                        user_id: format!("safe-test-{i}").into(),
                        name: format!("Fixture {i}").into(),
                        avatar_url: "".into(),
                        all_sum_amount: "".into(),
                    })
                    .collect();
            });
        });
        visual.run_until_parked();
        let next = visual
            .debug_bounds("sponsor-next")
            .expect("next button")
            .center();
        visual.simulate_click(next, Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| assert_eq!(cx.global::<SettingsPageState>().about_sponsors_page, 1));
        let next = visual
            .debug_bounds("sponsor-next")
            .expect("disabled next button")
            .center();
        visual.simulate_click(next, Modifiers::default());
        visual.update(|_, cx| assert_eq!(cx.global::<SettingsPageState>().about_sponsors_page, 1));
        let prev = visual
            .debug_bounds("sponsor-prev")
            .expect("previous button")
            .center();
        visual.simulate_click(prev, Modifiers::default());
        visual.update(|_, cx| assert_eq!(cx.global::<SettingsPageState>().about_sponsors_page, 0));
    }
}
