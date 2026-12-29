pub(crate) mod cache;
mod rows;
pub(super) use rows::Rows;
mod thumbnail;
pub(super) use thumbnail::Thumbnail;

use super::state::{DownloadPageState, DownloadTab};
use std::time::{Duration, Instant};
use crate::ui::components::{
    button::{command, selectable},
    icon::themed_icon,
};

use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(super) struct Page {
    pub index: usize,
    pub size: usize,
    pub total: Option<usize>,
    pub showing: usize,
    pub more: bool,
    pub loading: bool,
}

impl Page {
    pub fn known(index: usize, size: usize, total: usize) -> Self {
        let size = size.max(1);
        let index = index.min(total.div_ceil(size).saturating_sub(1));
        Self {
            index,
            size,
            total: Some(total),
            showing: total.saturating_sub(index * size).min(size),
            more: false,
            loading: false,
        }
    }

    pub fn count(&self) -> usize {
        self.total
            .map_or(self.index + 1 + usize::from(self.more), |n| {
                n.div_ceil(self.size.max(1))
            })
            .max(1)
    }

    pub fn footer(&self, c: &ThemeColors, go_to: fn(usize, &mut App), cx: &App, width: Pixels) -> Div {
        self.footer_with_state(c, go_to, cx, width, false)
    }

    pub fn footer_pending(&self, c: &ThemeColors, go_to: fn(usize, &mut App), cx: &App, width: Pixels) -> Div {
        self.footer_with_state(c, go_to, cx, width, true)
    }

    fn footer_with_state(&self, c: &ThemeColors, go_to: fn(usize, &mut App), cx: &App, width: Pixels, pending: bool) -> Div {
        if self.total == Some(0) {
            return div();
        }

        let c = c.system_actions();
        let count = self.count();
        let page = self.index.min(count - 1);
        let start = page.saturating_mul(self.size);
        let showing = self.showing;
        let total = self.total.map_or_else(|| "…".to_owned(), |v| v.to_string());
        let total_with_unit = t!("ManagePage.active_count", count = &total);
        let range: SharedString = if pending { t!("common.loading") } else { format!(
            "{}–{} / {total_with_unit}",
            start + usize::from(showing > 0),
            start + showing,
        ).into() };
        let compact = width < px(460.);
        let footer = v_stack()
            .w_full()
            .flex_none()
            .py(px(super::page_jump::FOOTER_INSET))
            .gap(px(5.))
            .border_t_1()
            .border_color(c.border)
            .text_size(px(12.))
            .text_color(c.text_secondary);
        let range = div().min_w(px(0.)).truncate().child(range);
        if count <= 1 {
            return footer.child(h_stack().h(px(super::page_jump::CAPSULE_HEIGHT)).items_center().child(range));
        }
        let prev = adjacent_page(page, count, false);
        let next = adjacent_page(page, count, true);
        let tab = cx.global::<DownloadPageState>().tab;
        let pager = cx.global::<DownloadPageState>().page_jump.clone();
        let count_label = if self.total.is_some() { count.to_string() } else { "…".to_owned() };
        let caption = t!("DownloadPage.pager_position", page = &(page + 1).to_string(), total = &count_label);
        let trigger_focus = pager.as_ref().map(|view| view.read(cx).trigger_focus.clone());
        let self_loading = self.loading && !pending;
        let known = self.total.is_some();
        let trigger = crate::ui::components::button::tinted_action(&c, "catalog-page-capsule")
            .w(px(super::page_jump::TRIGGER_WIDTH))
            .h(px(30.))
            .rounded_full()
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .when_some(trigger_focus, |button, focus| button.track_focus(&focus))
            .when(self_loading, |button| button.opacity(0.55))
            .child(caption)
            .on_click(move |_, window, cx| {
                if !self_loading {
                    if let Some(pager) = &pager {
                        pager.update(cx, |view, cx| {
                            view.toggle(tab, page, count, known, go_to, window, cx);
                        });
                    }
                }
            });
        let selectors = h_stack()
            .flex_none()
            .items_center()
            .gap(px(3.))
            .px(px(3.))
            .h(px(super::page_jump::CAPSULE_HEIGHT))
            .rounded_full()
            .bg(c.surface)
            .child(page_button(&c, "catalog-prev", prev, self_loading, go_to,
                themed_icon(lucide_gpui::icon!(chevron_left), 15., c.text_primary)))
            .child(trigger)
            .child(page_button(&c, "catalog-next", next, self_loading, go_to,
                themed_icon(lucide_gpui::icon!(chevron_right), 15., c.text_primary)));
        let rail = h_stack().w_full().items_center().justify_center();
        if compact {
            footer.child(range).child(rail.child(selectors))
        } else {
            footer.child(rail
                .child(div().flex_1().min_w(px(0.)).child(range))
                .child(selectors)
                .child(div().flex_1().min_w(px(0.))))
        }
    }
}

fn page_button(
    c: &ThemeColors,
    id: &'static str,
    target: Option<usize>,
    loading: bool,
    go_to: fn(usize, &mut App),
    content: impl IntoElement,
) -> Stateful<Div> {
    let enabled = target.is_some() && !loading;
    let c = *c;
    div()
        .id(id)
        .size(px(30.))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .when(enabled, |button| {
            button
                .tab_index(0)
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_hover))
                .focus_visible(move |s| s.bg(c.accent_wash))
                .active(|s| s.opacity(0.83))
        })
        .when(!enabled, |button| button.opacity(0.4))
        .child(content)
        .on_click(move |_, _, cx| {
            if let Some(target) = target.filter(|_| enabled) {
                go_to(target, cx);
            }
        })
}

fn adjacent_page(page_index: usize, total_pages: usize, forward: bool) -> Option<usize> {
    if forward {
        page_index.checked_add(1).filter(|&page| page < total_pages)
    } else {
        page_index.checked_sub(1)
    }
}

/// Category buttons keep the selected foreground/background pair even during
/// hover, as .kinds button.selected does in the reference.
pub(super) fn category_chip(c: &ThemeColors, id: impl Into<ElementId>, active: bool) -> Stateful<Div> {
    let ink = if active { c.paper } else { c.text_secondary };
    let fill = if active { c.text_primary } else { c.surface };
    let hover = if active { fill } else { c.surface_hover };
    let focus = c.accent_text;
    div().id(id).flex_none().h(px(31.)).px(px(16.)).rounded_full()
        .flex().items_center().justify_center().text_size(px(13.)).line_height(px(16.))
        .when(active, |chip| chip.font_weight(FontWeight::MEDIUM))
        .tab_index(0).cursor_pointer().text_color(ink).bg(fill)
        .border_1().border_color(transparent_black())
        .hover(move |style| style.bg(hover).text_color(ink))
        .focus_visible(move |style| style.border_color(focus).text_color(ink))
        .active(|style| style.opacity(0.88))
}

pub(super) fn tag(c: &ThemeColors, label: impl Into<SharedString>, highlight: bool) -> Div {
    div()
        .rounded(px(5.))
        .px(px(7.))
        .py(px(3.))
        .text_size(px(11.))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .text_color(if highlight {
            c.text_primary
        } else {
            c.text_secondary
        })
        .bg(if highlight {
            c.accent_wash
        } else {
            c.surface_hover
        })
        .child(label.into())
}

const PAGE_TURN_DURATION: Duration = Duration::from_millis(180);
const PAGE_TURN_TRAVEL: f32 = 14.;

#[derive(Clone, Copy)]
pub(super) struct PageTurn {
    page: usize,
    started: Instant,
    direction: f32,
}

pub(super) fn commit_page_turn(state: &mut DownloadPageState, tab: DownloadTab, from: usize, to: usize) {
    if from == to {
        return;
    }
    let slot = &mut state.page_turns[tab.index()];
    *slot = next_page_turn(*slot, Instant::now(), from, to);
}

fn next_page_turn(previous: Option<PageTurn>, now: Instant, from: usize, to: usize) -> Option<PageTurn> {
    if from == to {
        return previous;
    }
    // During rapid paging, commit the new page immediately rather than replay
    // a new entrance on top of the one being interrupted.
    if previous.is_some_and(|turn| now.saturating_duration_since(turn.started) < PAGE_TURN_DURATION) {
        return Some(PageTurn { page: to, started: now, direction: 0. });
    }
    Some(PageTurn { page: to, started: now, direction: if to > from { 1. } else { -1. } })
}

pub(super) fn present_page_turn(
    content: impl IntoElement + 'static,
    state: &DownloadPageState,
    window: &Window,
    page: usize,
) -> Div {
    let inner = v_stack().size_full().min_h(px(0.)).min_w(px(0.)).child(content);
    let tab = state.tab;
    let turn = state.page_turns[tab.index()].filter(|turn| {
        turn.page == page && turn.direction != 0. && !crate::core::ui_prefs::reduced_motion()
    });
    let (travel, progress) = turn.map_or((0., 1.), |turn| (
        PAGE_TURN_TRAVEL * turn.direction,
        crate::ui::animation::eased_progress(window.animation_time(), turn.started, PAGE_TURN_DURATION),
    ));
    let inner = inner.with_stable_sampled_animation(
        ("catalog-page-turn", tab.index()),
        AnimationProperty::clipped_translation_opacity(point(px(travel), px(0.)), Point::default(), 0.78, 1.),
        progress,
        progress < 1.,
    );
    div().size_full().min_h(px(0.)).min_w(px(0.)).overflow_hidden().child(inner)
}

#[cfg(test)]
mod page_turn_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn turns_follow_direction_without_restarting_during_fast_paging() {
        let t = Instant::now();
        let first = next_page_turn(None, t, 0, 1).unwrap();
        assert_eq!(first.direction, 1.);
        let rapid = next_page_turn(Some(first), t + Duration::from_millis(25), 1, 0).unwrap();
        assert_eq!(rapid.page, 0);
        assert_eq!(rapid.direction, 0.);
        let end = t + Duration::from_millis(500);
        assert_eq!(next_page_turn(Some(rapid), end, 2, 1).unwrap().direction, -1.);
        assert!(next_page_turn(None, t, 1, 1).is_none());
    }
}

pub(super) fn enter_content(
    state: &DownloadPageState,
    window: &Window,
    content: impl IntoElement + 'static,
) -> AnyElement {
    crate::ui::animation::fade_tab_content(
        v_stack().size_full().min_w(px(0.)).min_h(px(0.)).child(content),
        "catalog-tab-fade",
        state.tab_fade_started_at,
        window.animation_time(),
    )
}

pub(super) fn heading(c: &ThemeColors, title: impl IntoElement, extra: impl IntoElement) -> Div {
    h_stack()
        .flex_none()
        .h(px(35.))
        .items_center()
        .justify_between()
        .px(px(11.))
        .border_b_1()
        .border_color(c.border)
        .child(
            h_stack()
                .min_w(px(0.))
                .gap(px(6.))
                .items_center()
                .text_size(px(14.))
                .font_weight(FontWeight::BOLD)
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(c.text_secondary)
                .child(extra),
        )
}

const GRID_GAP: f32 = 15.;
const GRID_TILE_HEIGHT: f32 = 111.;
const GRID_TILE_MIN_WIDTH: f32 = 252.;
const GRID_SCROLLBAR_GUTTER: f32 = 12.;
const GRID_TOP: f32 = 2.;
const GRID_BOTTOM: f32 = 4.;

pub(super) fn grid_columns(viewport_width: Pixels) -> usize {
    use crate::ui::components::page_shell::{PAGE_INSET_X, PAGE_MAX_WIDTH};
    let inset = crate::ui::components::tabs::section_content_inset(viewport_width);
    let width = (viewport_width - PAGE_INSET_X * 2.).min(PAGE_MAX_WIDTH)
        - inset * 2. - px(GRID_SCROLLBAR_GUTTER);
    (((width + px(GRID_GAP)) / px(GRID_TILE_MIN_WIDTH + GRID_GAP)).floor() as usize).max(1)
}

/// Capacity uses the same row pitch and insets as the real grid. Keep one
/// scrollable row even when accessibility or a short window clips its height.
pub(super) fn grid_capacity(viewport_width: Pixels, results_height: Pixels) -> usize {
    let usable = results_height - px(GRID_TOP + GRID_BOTTOM);
    let rows = (((usable + px(GRID_GAP)) / px(GRID_TILE_HEIGHT + GRID_GAP)).floor() as usize).max(1);
    grid_columns(viewport_width).saturating_mul(rows)
}

pub(super) const DISCOVERY_ROW_HEIGHT: f32 = 84.;

fn grid_row(columns: usize, items: impl IntoIterator<Item = AnyElement>) -> Div {
    let mut items = items.into_iter();
    h_stack().w_full().min_w(px(0.)).gap(px(GRID_GAP))
        .children((0..columns).map(|_| div().flex_1().min_w(px(0.)).children(items.next())))
}

pub(super) fn layout_items(
    mode: super::state::ResourceViewMode,
    columns: usize,
    items: impl IntoIterator<Item = AnyElement>,
) -> Div {
    if mode == super::state::ResourceViewMode::List {
        return v_stack().w_full().children(items);
    }
    let mut items = items.into_iter().peekable();
    let mut grid = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(GRID_GAP))
        .pt(px(GRID_TOP))
        .pb(px(GRID_BOTTOM));
    while items.peek().is_some() {
        grid = grid.child(grid_row(columns, items.by_ref().take(columns)));
    }
    grid
}

pub(super) fn item_for(
    mode: super::state::ResourceViewMode,
    c: &ThemeColors,
    id: impl Into<ElementId>,
    logo: impl IntoElement,
    name: SharedString,
    summary: SharedString,
    meta: impl IntoElement,
    action: impl IntoElement,
) -> Stateful<Div> {
    if mode == super::state::ResourceViewMode::List {
        return item(c, id, logo, name, summary, meta, action);
    }
    selectable(c, id)
        .w_full()
        .min_w(px(0.))
        .min_h(px(GRID_TILE_HEIGHT))
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(13.))
        .border_1()
        .border_color(c.border)
        .rounded(px(16.))
        .bg(c.paper)
        .child(
            h_stack()
                .min_w(px(0.))
                .items_center()
                .gap(px(11.))
                .child(
                    center()
                        .size(px(40.))
                        .flex_none()
                        .rounded(px(8.))
                        .overflow_hidden()
                        .child(logo),
                )
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(3.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(15.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(c.text_secondary)
                                .child(summary),
                        ),
                ),
        )
        .child(
            h_stack()
                .w_full()
                .min_w(px(0.))
                .items_center()
                .gap(px(7.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_color(c.text_secondary)
                        .text_size(px(11.))
                        .child(meta),
                )
                .child(action),
        )
}
pub(super) const ROW_HEIGHT: f32 = 70.;
pub(super) fn item(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    logo: impl IntoElement,
    name: SharedString,
    summary: SharedString,
    meta: impl IntoElement,
    action: impl IntoElement,
) -> Stateful<Div> {
    selectable(c, id)
        .w_full()
        .flex()
        .items_center()
        .min_w(px(0.))
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(10.))
        .gap(px(8.))
        .border_b_1()
        .border_color(c.border)
        .child(
            center()
                .size(px(38.))
                .flex_none()
                .rounded(px(8.))
                .overflow_hidden()
                .child(logo),
        )
        .child(
            v_stack()
                .min_w(px(0.))
                .flex_1()
                .overflow_hidden()
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::BOLD)
                        .line_height(px(17.))
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(14.))
                        .text_color(c.text_secondary)
                        .truncate()
                        .child(summary),
                )
                .child(
                    h_stack()
                        .h(px(14.))
                        .line_height(px(14.))
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(11.))
                        .text_color(c.text_secondary)
                        .whitespace_nowrap()
                        .child(meta),
                ),
        )
        .child(action)
}

pub(super) fn install(c: &ThemeColors, id: impl Into<ElementId>) -> Stateful<Div> {
    let c = c.system_actions();
    command(&c, id, false)
        .h(px(31.))
        .min_w(px(50.))
        .px(px(10.))
        .rounded_full()
        .border_0()
        .bg(c.accent_wash)
        .text_color(c.accent_text)
        .text_size(px(13.))
        .child(t!("common.install"))
}

pub(super) fn logo(c: &ThemeColors, path: &'static str) -> Div {
    center()
        .size_full()
        .rounded(px(8.))
        .bg(c.accent_wash)
        .child(themed_icon(path, 19., c.accent_text))
}

fn loading_geometry(mode: super::state::ResourceViewMode, width: Pixels, page_size: usize)
    -> (usize, usize, f32)
{
    use super::state::ResourceViewMode;
    let (columns, pitch) = match mode {
        ResourceViewMode::List => (1, DISCOVERY_ROW_HEIGHT),
        ResourceViewMode::Grid => (grid_columns(width), GRID_TILE_HEIGHT + GRID_GAP),
    };
    (columns, page_size.div_ceil(columns), pitch)
}

/// Use the catalog's actual layout inputs and let GPUI realize only rows within
/// the content viewport. No window-height estimate or fixed placeholder count.
pub(super) fn loading_catalog(
    id: &'static str,
    c: &ThemeColors,
    mode: super::state::ResourceViewMode,
    width: Pixels,
    page_size: usize,
) -> Div {
    use super::state::ResourceViewMode;
    let c = *c;
    let compact = width <= px(760.);
    let (columns, rows, pitch) = loading_geometry(mode, width, page_size);
    let list = uniform_list_each(
        id,
        rows,
        move |row, _, _| {
            if mode == ResourceViewMode::List {
                return loading_row(&c, compact, row);
            }
            let start = row * columns;
            let end = (start + columns).min(page_size);
            grid_row(columns, (start..end).map(|index| loading_tile(&c, index).into_any_element()))
                .h(px(pitch)).pb(px(GRID_GAP))
        },
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(pitch))
    .flex_1().min_h(px(0.)).min_w(px(0.))
    .scrollbar_width(px(0.));
    v_stack().size_full().min_h(px(0.)).min_w(px(0.))
        .when(mode == ResourceViewMode::Grid, |shell| shell.pt(px(GRID_TOP)))
        .child(list)
}

fn loading_row(c: &ThemeColors, compact: bool, row: usize) -> Div {
    use crate::ui::components::skeleton::{skeleton_text, static_block, text_lines};
    let gap = px(if compact { 10. } else { 14. });
    h_stack().w_full().min_w(px(0.)).h(px(DISCOVERY_ROW_HEIGHT)).px(px(10.))
        .gap(gap).items_center().border_b_1().border_color(c.border)
        .child(static_block(px(38.), px(38.), px(8.), c.text_secondary, 0.10).flex_none())
        .child(div().flex_1().min_w(px(0.)).child(skeleton_text(
            format!("explore-loading-row-{row}").into(),
            text_lines(c, if compact { &[(108., 10.), (72., 8.), (170., 9.)] }
                else { &[(155., 10.), (222., 9.)] }, px(6.)),
        )))
        .when(!compact, |shell| shell.child(static_block(
            px(58.), px(8.), px(4.), c.text_secondary, 0.10,
        ).flex_none()))
        .child(static_block(px(50.), px(31.), px(16.), c.text_secondary, 0.10).flex_none())
}

fn loading_tile(c: &ThemeColors, index: usize) -> Div {
    use crate::ui::components::skeleton::{skeleton_text, static_block, text_lines};
    v_stack().w_full().min_w(px(0.)).h(px(GRID_TILE_HEIGHT))
        .gap(px(10.)).p(px(13.)).border_1().border_color(c.border).rounded(px(16.)).bg(c.paper)
        .child(h_stack().min_w(px(0.)).items_center().gap(px(11.))
            .child(static_block(px(40.), px(40.), px(8.), c.text_secondary, 0.10).flex_none())
            .child(div().flex_1().min_w(px(0.)).child(skeleton_text(
                format!("explore-loading-tile-{index}").into(),
                text_lines(c, &[(107., 11.), (161., 9.)], px(6.)),
            ))))
        .child(h_stack().w_full().min_w(px(0.)).items_center().justify_between().gap(px(7.))
            .child(static_block(px(58.), px(8.), px(4.), c.text_secondary, 0.10).max_w(relative(0.5)))
            .child(static_block(px(50.), px(31.), px(16.), c.text_secondary, 0.10).flex_none()))
}
#[cfg(test)]
mod pager_navigation_tests {
    use super::adjacent_page;

    #[test]
    fn arrows_compute_a_new_page_before_requesting_results() {
        assert_eq!(adjacent_page(0, 3, true), Some(1));
        assert_eq!(adjacent_page(1, 3, true), Some(2));
        assert_eq!(adjacent_page(2, 3, false), Some(1));
        assert_eq!(adjacent_page(1, 3, false), Some(0));
    }

    #[test]
    fn arrows_respect_bounds_and_do_not_overflow() {
        assert_eq!(adjacent_page(0, 3, false), None);
        assert_eq!(adjacent_page(2, 3, true), None);
        assert_eq!(adjacent_page(0, 0, true), None);
        assert_eq!(adjacent_page(usize::MAX, usize::MAX, true), None);
    }
}

#[cfg(test)]
mod grid_tests {
    #[::core::prelude::v1::test]
    fn loading_rows_use_page_size_and_keep_partial_grid_rows() {
        use super::super::state::ResourceViewMode::{Grid, List};
        use super::{DISCOVERY_ROW_HEIGHT, GRID_GAP, GRID_TILE_HEIGHT, loading_geometry};
        use gpui::px;
        assert_eq!(loading_geometry(List, px(1200.), 7), (1, 7, DISCOVERY_ROW_HEIGHT));
        assert_eq!(loading_geometry(Grid, px(500.), 7), (1, 7, GRID_TILE_HEIGHT + GRID_GAP));
        assert_eq!(loading_geometry(Grid, px(760.), 7), (2, 4, GRID_TILE_HEIGHT + GRID_GAP));
        assert_eq!(loading_geometry(Grid, px(1069.), 7), (3, 3, GRID_TILE_HEIGHT + GRID_GAP));
        assert_eq!(loading_geometry(Grid, px(1200.), 0).1, 0);
    }

    #[test]
    fn grid_capacity_tracks_complete_rows_and_usable_column_width() {
        use super::{grid_capacity, grid_columns};
        use gpui::px;
        assert_eq!(grid_columns(px(500.)), 1);
        assert_eq!(grid_columns(px(760.)), 2);
        assert_eq!(grid_columns(px(1069.)), 3);
        assert_eq!(grid_columns(px(1366.)), 4);
        assert_eq!(grid_capacity(px(1069.), px(433.)), 9);
        assert_eq!(grid_capacity(px(1069.), px(368.)), 6);
        assert_eq!(grid_capacity(px(760.), px(100.)), 2);
    }
}
