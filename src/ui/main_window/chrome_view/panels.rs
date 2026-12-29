use super::*;
use crate::ui::components::input::Input;
use crate::ui::components::{
    button::{command, icon_action},
    icon::themed_icon,
    instance,
    tooltip::Tooltip,
};
use crate::ui::navigation;
use crate::ui::views::manage::state::ManagedVersionEntry;
use std::sync::Arc;

#[derive(Default)]
struct PickerFilter {
    revision: Option<u64>,
    query: SharedString,
    // No index allocation or catalog scan for the common, unfiltered case.
    indices: Option<Arc<[usize]>>,
}

impl PickerFilter {
    fn update(&mut self, query: SharedString, revision: u64, versions: &[ManagedVersionEntry]) {
        if self.revision == Some(revision) && self.query == query {
            return;
        }
        let needle = query.trim().to_lowercase();
        self.indices = (!needle.is_empty()).then(|| {
            versions
                .iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    crate::ui::state::instance_picker::matches(
                        &needle,
                        [&v.folder, &v.name, &v.version, &v.manifest_version],
                    )
                    .then_some(i)
                })
                .collect()
        });
        self.query = query;
        self.revision = Some(revision);
    }
    fn count(&self, total: usize) -> usize {
        self.indices.as_ref().map_or(total, |indices| indices.len())
    }
    fn source_index(&self, displayed: usize) -> Option<usize> {
        self.indices
            .as_ref()
            .map_or(Some(displayed), |indices| indices.get(displayed).copied())
    }
}

#[derive(Default)]
pub(super) struct Sheet {
    pub(super) visible: bool,
    closing: bool,
    y: f32,
    velocity: f32,
    last: Option<Instant>,
    detent_motion: Option<crate::ui::animation::SpringValue>,
    search_open: bool,
    search_motion: Option<crate::ui::animation::SpringValue>,
    revealed_selection: bool,
    filter: PickerFilter,
    highlight: Option<usize>,
    scroll: UniformListScrollHandle,
}

const SHEET_HEAD: f32 = 59.;
const SHEET_FOOT: f32 = 65.;
// Search lives inside the heading. It does not change the dialog detent,
// list viewport or footer position.
const PICKER_SEARCH_HEIGHT: f32 = 38.;
const SHEET_MAX_ROWS: usize = 4;
const SHEET_BORDER: f32 = 2.;
const SHEET_TRAVEL: f32 = 8.;
const SHEET_OMEGA: f32 = 18.;

#[derive(Debug)]
struct LaunchSheetSize {
    width: f32,
    height: f32,
    rows: usize,
}

fn launch_sheet_size(viewport: Size<Pixels>, len: usize) -> LaunchSheetSize {
    let w = viewport.width / px(1.);
    let h = viewport.height / px(1.);
    let row_height = instance::LAUNCHER_ROW_HEIGHT / px(1.);
    let fixed = SHEET_HEAD + SHEET_FOOT + SHEET_BORDER;
    let space = (h * 0.90 - fixed).max(row_height);
    let rows = len
        .max(1)
        .min(SHEET_MAX_ROWS)
        .min((space / row_height).floor() as usize);
    LaunchSheetSize {
        width: 472_f32.min((w * 0.94).max(1.)),
        height: (fixed + rows as f32 * row_height).min(h * 0.90),
        rows,
    }
}

impl Sheet {
    pub(super) fn search_is_open(&self) -> bool {
        self.search_open
    }

    pub(super) fn set_search_open(&mut self, open: bool) {
        self.search_open = open;
    }

    fn search_progress(&mut self, now: Instant, reduced: bool, physical_span: f32) -> (f32, bool) {
        let motion = self
            .search_motion
            .get_or_insert_with(|| crate::ui::animation::SpringValue::new(0.));
        let target = if self.search_open { 1. } else { 0. };
        if reduced {
            motion.snap_to(target);
        } else {
            motion.retarget(target, now);
        }
        let sample = motion.sample(now);
        // SpringValue's generic normalized threshold can keep a short control
        // rendering long after it has stopped moving a physical pixel. Stop
        // only once both remaining displacement and velocity are unobservable.
        let span = physical_span.max(1.);
        if sample.done
            || ((target - sample.value).abs() * span <= 0.5 && sample.velocity.abs() * span <= 18.)
        {
            motion.snap_to(target);
            (target, false)
        } else {
            (sample.value.clamp(0., 1.), true)
        }
    }

    pub(super) fn reset_query(&mut self, filtering: bool) {
        self.highlight = None;
        self.revealed_selection = filtering;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    pub(super) fn open(&mut self, reduced: bool) {
        if !self.visible {
            self.y = SHEET_TRAVEL;
            self.velocity = 0.;
        }
        self.visible = true;
        self.closing = false;
        self.last = None;
        if reduced {
            self.y = 0.;
            self.velocity = 0.;
        }
    }
    pub(super) fn close(&mut self) {
        self.closing = true;
        self.last = None;
    }
    fn opacity(&self) -> f32 {
        let travel = (self.y / SHEET_TRAVEL).clamp(0., 1.);
        1. - travel * travel
    }
    fn advance(&mut self, now: Instant, reduced: bool) -> bool {
        let target = if self.closing { SHEET_TRAVEL } else { 0. };
        let last = self.last.replace(now).unwrap_or(now);
        let dt = now.saturating_duration_since(last).as_secs_f32();
        // Critically damped spring, integrated in closed form. Retargeting changes
        // only the equilibrium; position and momentum survive the interruption.
        let x = self.y - target;
        let rate = self.velocity + SHEET_OMEGA * x;
        let decay = (-SHEET_OMEGA * dt).exp();
        self.y = target + (x + rate * dt) * decay;
        self.velocity = (self.velocity - SHEET_OMEGA * rate * dt) * decay;
        if reduced || ((self.y - target).abs() < 0.45 && self.velocity.abs() < 7.) {
            self.y = target;
            self.velocity = 0.;
            self.visible = !self.closing;
            self.last = None;
            false
        } else {
            true
        }
    }
}

fn close(cx: &mut App) {
    chrome::show(Panel::Closed, cx);
}

impl AppChromeView {
    pub(super) fn layer(&self, backdrop: Div) -> Div {
        div()
            .absolute()
            .inset_0()
            .track_focus(&self.panel_focus)
            .tab_group()
            .child(
                backdrop
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                        close(cx);
                    }),
            )
    }

    fn refresh_picker_filter(&mut self, cx: &App) {
        let state = cx.global::<ManagePageState>();
        self.sheet.filter.update(
            self.picker_input.read(cx).value(),
            state.versions_revision,
            &state.versions,
        );
    }

    fn picker_cursor(&self, state: &ManagePageState) -> usize {
        let len = self.sheet.filter.count(state.versions.len());
        let default = || {
            if self.sheet.filter.indices.is_some() {
                return 0;
            }
            state
                .selected()
                .and_then(|selected| {
                    state
                        .versions
                        .iter()
                        .position(|item| item.path == selected.path)
                })
                .unwrap_or(0)
        };
        self.sheet
            .highlight
            .unwrap_or_else(default)
            .min(len.saturating_sub(1))
    }

    pub(super) fn choose_highlighted(&mut self, cx: &mut Context<Self>) {
        self.refresh_picker_filter(cx);
        let state = cx.global::<ManagePageState>();
        let Some(item) = self
            .sheet
            .filter
            .source_index(self.picker_cursor(state))
            .and_then(|i| state.versions.get(i))
        else {
            return;
        };
        let (folder, path) = (item.folder.clone(), item.path.clone());
        if cx.update_global(|s: &mut ManagePageState, _| s.select(&folder, &path)) {
            crate::ui::main_window::finish_instance_switch(cx);
        }
    }

    fn toggle_picker_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_picker_search(!self.sheet.search_is_open(), window, cx);
    }

    fn set_picker_search(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel != Panel::Launcher {
            return;
        }
        self.sheet.set_search_open(open);
        if open {
            self.picker_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else {
            self.picker_input
                .update(cx, |state, cx| state.set_text("", cx));
            self.sheet.reset_query(false);
            if cx.global::<ManagePageState>().versions.is_empty() {
                self.panel_focus.focus(window, cx);
            } else {
                self.picker_search_focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn launch_sheet(
        &mut self,
        c: &ThemeColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.refresh_picker_filter(cx);
        let state = cx.global::<ManagePageState>();
        let len = state.versions.len();
        let visible_len = self.sheet.filter.count(len);
        let highlighted = (self.sheet.highlight.is_some() || self.sheet.filter.indices.is_some())
            .then(|| self.picker_cursor(state));
        let size = launch_sheet_size(window.viewport_size(), len);
        let now = window.animation_time();
        let (search_progress, search_animating) =
            self.sheet
                .search_progress(now, self.reduced, size.width * window.scale_factor());
        if search_animating {
            request_layout_frame(window);
        }
        let detent = self
            .sheet
            .detent_motion
            .get_or_insert_with(|| crate::ui::animation::SpringValue::new(size.height));
        if self.reduced {
            detent.snap_to(size.height);
        } else {
            detent.retarget(size.height, now);
        }
        let detent_sample = detent.sample(now);
        if !detent_sample.done {
            request_layout_frame(window);
        }
        // Only catalog/viewport changes retarget the sheet. Disclosure is
        // isolated to the heading so neither the virtual list nor footer moves.
        let height = detent_sample
            .value
            .min(window.viewport_size().height / px(1.) * 0.90);
        if self.sheet.advance(window.animation_time(), self.reduced) {
            request_layout_frame(window);
        }
        if !self.sheet.visible {
            return div().into_any_element();
        }
        let offset = self.sheet.y;
        let opacity = self.sheet.opacity();
        let closing = self.sheet.closing;
        if closing && opacity <= 0. {
            return div().into_any_element();
        }
        let search_action = (len != 0 || self.sheet.search_is_open()).then(|| {
            let expanded = self.sheet.search_is_open();
            let quiet = ThemeColors {
                text_primary: if expanded {
                    c.text_primary
                } else {
                    c.text_muted
                },
                ..*c
            };
            Tooltip::new(if expanded {
                t!("Dock.close_search")
            } else {
                t!("ManagePage.search_placeholder")
            })
            .attach(
                icon_action(&quiet, "launch-sheet-search", lucide_gpui::icon!(search))
                    .debug_selector(|| "launch-sheet-search".to_owned())
                    .track_focus(&self.picker_search_focus)
                    .size(px(30.))
                    .rounded_full()
                    .border_color(transparent_black())
                    .bg(if expanded { c.surface_hover } else { c.surface })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_picker_search(window, cx);
                    })),
            )
            .into_any_element()
        });
        // The heading stays at a fixed height; only the horizontal search
        // field grows, from the magnifier toward the title. The title and
        // toolbar share a stable slot, so wrapping cannot resize the modal.
        let heading = div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .h(px(PICKER_SEARCH_HEIGHT))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .opacity((1. - search_progress * 1.6).max(0.))
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(18.))
                            .line_height(px(26.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("Dock.select")),
                    ),
            )
            .when(
                self.sheet.search_is_open() || search_progress > 0.,
                |heading| {
                    heading.child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .w(relative(0.15 + search_progress * 0.85))
                            .opacity(search_progress)
                            .child(
                                Input::new(&self.picker_input)
                                    .w_full()
                                    .h_full()
                                    .cleanable(true),
                            ),
                    )
                },
            );
        let head = crate::ui::components::dialog::title_bar_with_content(
            c,
            heading,
            search_action,
            false,
            close,
        );
        let list = if visible_len == 0 {
            center()
                .flex_1()
                .min_h(px(0.))
                .px(px(12.))
                .text_size(px(13.))
                .text_color(c.text_secondary)
                .child(if len != 0 {
                    t!("Dock.no_matches")
                } else {
                    state.error.clone().unwrap_or_else(|| {
                        if state.loading {
                            t!("common.loading")
                        } else {
                            t!("common.no_installed")
                        }
                    })
                })
                .into_any_element()
        } else {
            let selected = state.selected().map(|v| v.path.clone());
            let indices = self.sheet.filter.indices.clone();
            if !self.sheet.revealed_selection {
                self.sheet.revealed_selection = true;
                if let Some(index) = state
                    .versions
                    .iter()
                    .position(|entry| selected.as_ref() == Some(&entry.path))
                    .filter(|index| *index >= size.rows)
                {
                    self.sheet
                        .scroll
                        .scroll_to_item(index, ScrollStrategy::Center);
                }
            }
            let versions = state.versions.clone();
            let colors = *c;
            div()
                .flex_1()
                .min_h(px(0.))
                .px(px(24.))
                .child(
                    uniform_list_each("launch-items", visible_len, move |index, _, _| {
                        let entry = &versions[indices.as_ref().map_or(index, |items| items[index])];
                        instance::switch_row(
                            &colors,
                            entry,
                            selected.as_ref() == Some(&entry.path),
                            index > 0,
                        )
                        .when(highlighted == Some(index), |row| {
                            row.bg(colors.surface_hover)
                        })
                    })
                    .with_item_height(instance::LAUNCHER_ROW_HEIGHT)
                    .scrollbar_width(px(6.))
                    .track_scroll(self.sheet.scroll.clone())
                    .size_full(),
                )
                .into_any_element()
        };
        let actions = c.system_actions();
        let foot = h_stack()
            .h(px(SHEET_FOOT))
            .items_center()
            .justify_end()
            .gap(px(9.))
            .flex_none()
            .border_t_1()
            .border_color(c.border)
            .px(px(22.))
            .child(
                command(&actions, "launch-sheet-library", false)
                    .h(px(34.))
                    .px(px(15.))
                    .rounded(px(10.))
                    .border_color(transparent_black())
                    .child(themed_icon(lucide_gpui::icon!(boxes), 15., c.text_primary))
                    .child(t!("TopNav.library"))
                    .on_click(|_, _, cx| {
                        cx.update_global(|state: &mut ManagePageState, _| {
                            state.enter_from_home = false;
                            state.select_tab(crate::ui::views::manage::state::ManageTab::Overview);
                        });
                        navigation::set_route(cx, AppRoute::Manage);
                    }),
            )
            .child(
                command(&actions, "launch-sheet-install", true)
                    .h(px(34.))
                    .px(px(15.))
                    .rounded(px(10.))
                    .child(themed_icon(
                        lucide_gpui::icon!(plus),
                        15.,
                        actions.btn_primary_text,
                    ))
                    .child(t!("TopNav.install_new_version"))
                    .on_click(|_, w, cx| {
                        navigation::set_route(cx, AppRoute::Download);
                        crate::ui::views::download::select_tab(
                            crate::ui::views::download::state::DownloadTab::Game,
                            w,
                            cx,
                        );
                    }),
            );
        let sheet = crate::ui::components::dialog::container(c, px(size.width))
            .id("launch-sheet")
            .occlude()
            .w(px(size.width))
            .h(px(height))
            .opacity(opacity)
            .child(head)
            .child(list)
            .child(foot);
        let backdrop =
            crate::ui::components::modal::backdrop_surface(c.backdrop.alpha(0.28)).opacity(opacity);
        let layer = if closing {
            // Preserve reversibility: the fading backdrop is paint-only here.
            div().absolute().inset_0().child(backdrop)
        } else {
            self.layer(backdrop)
        };
        layer
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.panel != Panel::Launcher {
                    return;
                }
                let key = &event.keystroke;
                if key.key == "f"
                    && (key.modifiers.control || key.modifiers.platform)
                    && !key.modifiers.alt
                    && !key.modifiers.shift
                    && !cx.global::<ManagePageState>().versions.is_empty()
                {
                    this.set_picker_search(true, window, cx);
                    cx.stop_propagation();
                    return;
                }
                let input = this.picker_input.read(cx);
                if key.key == "escape" && this.sheet.search_is_open() {
                    if !input.is_composing() {
                        this.set_picker_search(false, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if !this.sheet.search_is_open()
                    || !input.focus_handle(cx).is_focused(window)
                    || input.is_composing()
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => -1,
                    "down" => 1,
                    _ => return,
                };
                this.refresh_picker_filter(cx);
                let state = cx.global::<ManagePageState>();
                let count = this.sheet.filter.count(state.versions.len());
                if count > 0 {
                    let next = this
                        .picker_cursor(state)
                        .saturating_add_signed(delta)
                        .min(count - 1);
                    this.sheet.highlight = Some(next);
                    this.sheet
                        .scroll
                        .scroll_to_item(next, ScrollStrategy::Center);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().relative().top(px(offset)).child(sheet)),
            )
            .into_any_element()
    }

    pub(super) fn instance_commands(
        &self,
        c: &ThemeColors,
        instance: Option<&crate::ui::views::manage::state::ManagedVersionEntry>,
    ) -> Div {
        use crate::ui::components::{dialog, scroll::ScrollableElement};
        use crate::ui::views::manage::state::{InstanceAction, ManageTab};
        let heading = instance
            .map(|entry| entry.display_name())
            .unwrap_or_else(|| t!("Dock.add"));
        let simple_row = |id, label, glyph| {
            command(c, id, false)
                .h(px(40.))
                .w_full()
                .justify_start()
                .bg(transparent_black())
                .border_color(transparent_black())
                .child(themed_icon(glyph, 16., c.text_primary))
                .child(label)
        };
        let tab_cell = |id, label, glyph| {
            command(c, id, false)
                .flex_1()
                .min_w(px(0.))
                .h(px(66.))
                .flex_col()
                .justify_center()
                .items_center()
                .gap(px(4.))
                .bg(transparent_black())
                .border_color(transparent_black())
                .child(themed_icon(glyph, 17., c.text_primary))
                .child(label)
        };
        let mut rows = v_stack().px(px(24.)).pt(px(4.)).pb(px(18.)).gap(px(4.));
        if let Some(instance) = instance {
            let path = instance.path.clone();
            let queue = move |command, cx: &mut App| {
                cx.update_global(|state: &mut ManagePageState, _| {
                    if state.selected().is_some_and(|entry| entry.path == path) {
                        state.pending_instance_action = Some((path.clone(), command));
                        state.enter_from_home = true;
                        state.select_tab(ManageTab::Overview);
                    }
                });
                navigation::set_route(cx, AppRoute::Manage);
            };
            let tabs = [
                (
                    ManageTab::Map,
                    t!("ManagePage.tabs.maps"),
                    lucide_gpui::icon!(map),
                ),
                (
                    ManageTab::Mod,
                    t!("ManagePage.tabs.mods"),
                    lucide_gpui::icon!(blocks),
                ),
                (
                    ManageTab::ResourcePack,
                    t!("ManagePage.tabs.resource"),
                    lucide_gpui::icon!(layers),
                ),
                (
                    ManageTab::SkinPack,
                    t!("ManagePage.tabs.skins"),
                    lucide_gpui::icon!(shirt),
                ),
                (
                    ManageTab::Cape,
                    t!("ManagePage.tabs.capes"),
                    lucide_gpui::icon!(shirt),
                ),
                (
                    ManageTab::Server,
                    t!("ManagePage.tabs.servers"),
                    lucide_gpui::icon!(server),
                ),
                (
                    ManageTab::Screenshot,
                    t!("ManagePage.tabs.screenshots"),
                    lucide_gpui::icon!(camera),
                ),
                (
                    ManageTab::Statistics,
                    t!("ManagePage.tabs.statistics"),
                    lucide_gpui::icon!(chart_column),
                ),
            ];
            for (row, entries) in tabs.chunks(3).enumerate() {
                let mut grid = h_stack().w_full().gap(px(8.));
                for (tab, title, glyph) in entries {
                    let tab = *tab;
                    grid = grid.child(
                        tab_cell(("home-instance-tile", tab.index()), title.clone(), *glyph)
                            .on_click(move |_, _, cx| {
                                cx.update_global(|state: &mut ManagePageState, _| {
                                    state.enter_from_home = true;
                                    state.select_tab(tab);
                                });
                                navigation::set_route(cx, AppRoute::Manage);
                            }),
                    );
                }
                if row == 2 {
                    let queue = queue.clone();
                    grid = grid.child(
                        tab_cell(
                            ("home-instance-tile", usize::MAX),
                            t!("Library.preferences"),
                            lucide_gpui::icon!(sliders_horizontal),
                        )
                        .on_click(move |_, _, cx| queue(InstanceAction::Settings, cx)),
                    );
                }
                rows = rows.child(grid);
            }
            rows = rows
                .child(div().h(px(1.)).my(px(8.)).bg(c.border))
                .child(
                    simple_row(
                        "home-instance-theme",
                        t!("TopNav.instance_theme"),
                        lucide_gpui::icon!(moon),
                    )
                    .on_click(|_, _, cx| ThemeState::toggle_global(cx)),
                )
                .child(
                    simple_row(
                        "home-instance-icon",
                        t!("TopNav.edit_icon"),
                        lucide_gpui::icon!(image),
                    )
                    .on_click(|_, _, cx| chrome::show(Panel::InstanceIcon, cx)),
                );
            let cover_target = instance.path.clone();
            rows = rows.child(
                simple_row("home-instance-cover", t!("Library.cover_choose"), lucide_gpui::icon!(image))
                    .on_click(move |_, _, cx| chrome::show_instance_cover_for(cover_target.clone(), cx)),
            );
            for (id, label, glyph, action) in [
                (
                    "home-instance-rename",
                    t!("Library.rename"),
                    lucide_gpui::icon!(pencil),
                    InstanceAction::Rename,
                ),
                (
                    "home-instance-open",
                    t!("Library.open"),
                    lucide_gpui::icon!(folder_open),
                    InstanceAction::OpenFolder,
                ),
                (
                    "home-instance-shortcut",
                    t!("Library.shortcut"),
                    lucide_gpui::icon!(external_link),
                    InstanceAction::Shortcut,
                ),
                (
                    "home-instance-remove",
                    t!("Library.remove"),
                    lucide_gpui::icon!(trash_2),
                    InstanceAction::Remove,
                ),
            ] {
                let queue = queue.clone();
                rows = rows.child(
                    simple_row(id, label, glyph)
                        .when(matches!(action, InstanceAction::Remove), |row| {
                            row.text_color(c.danger)
                        })
                        .on_click(move |_, _, cx| queue(action, cx)),
                );
            }
        } else {
            rows = rows
                .child(
                    simple_row(
                        "home-add-install",
                        t!("Library.install"),
                        lucide_gpui::icon!(download),
                    )
                    .on_click(|_, w, cx| {
                        navigation::set_route(cx, AppRoute::Download);
                        crate::ui::views::download::select_tab(
                            crate::ui::views::download::state::DownloadTab::Game,
                            w,
                            cx,
                        );
                    }),
                )
                .child(
                    simple_row(
                        "home-add-import",
                        t!("Library.import"),
                        lucide_gpui::icon!(upload),
                    )
                    .on_click(|_, w, cx| {
                        close(cx);
                        crate::ui::views::manage::pick_version_package(w, cx);
                    }),
                );
        }
        self.layer(crate::ui::components::modal::backdrop_surface(c.backdrop))
            .flex()
            .items_center()
            .justify_center()
            .px(px(16.))
            .child(
                dialog::container(c, px(472.))
                    .occlude()
                    .child(dialog::title_bar(c, heading, close))
                    .child(div().min_h(px(0.)).overflow_y_scrollbar().child(rows)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Sheet, launch_sheet_size};
    use gpui::{px, size};
    use std::time::{Duration, Instant};

    #[test]
    fn centered_picker_fits_whole_rows_in_ninety_percent_of_viewport() {
        for (width, height) in [(760., 500.), (972., 600.), (1920., 1032.)] {
            let viewport = size(px(width), px(height));
            let dialog = launch_sheet_size(viewport, 25);
            assert!(dialog.height <= height * 0.90);
            assert!(dialog.width <= width * 0.94);
            assert!(dialog.rows > 0 && dialog.rows <= 4);
        }
        let wide = size(px(1366.), px(1200.));
        assert_eq!(launch_sheet_size(wide, 12).rows, 4);
        assert_eq!(launch_sheet_size(wide, 2).rows, 2);
    }

    #[test]
    fn search_disclosure_reverses_from_its_current_value_and_settles() {
        let now = Instant::now();
        let mut sheet = Sheet::default();
        assert_eq!(sheet.search_progress(now, false, 472.), (0., false));
        sheet.set_search_open(true);
        assert_eq!(sheet.search_progress(now, false, 472.), (0., true));
        let partial_time = now + Duration::from_millis(100);
        let (partial, animating) = sheet.search_progress(partial_time, false, 472.);
        assert!(animating && partial > 0. && partial < 1.);
        sheet.set_search_open(false);
        let (reversed, _) = sheet.search_progress(partial_time, false, 472.);
        assert!((partial - reversed).abs() < 0.0001);
        let closing_time = partial_time + Duration::from_millis(100);
        let (closing, _) = sheet.search_progress(closing_time, false, 472.);
        assert!(closing < partial);
        sheet.set_search_open(true);
        let (reopened, _) = sheet.search_progress(closing_time, false, 472.);
        assert!((closing - reopened).abs() < 0.0001);
        assert_eq!(
            sheet.search_progress(now + Duration::from_secs(5), false, 472.),
            (1., false)
        );
        sheet.set_search_open(false);
        sheet.search_progress(now + Duration::from_secs(5), false, 472.);
        assert_eq!(
            sheet.search_progress(now + Duration::from_secs(10), false, 472.),
            (0., false)
        );
    }

    #[test]
    fn disclosure_stops_when_subpixel_tail_is_no_longer_visible() {
        let now = Instant::now();
        for physical_span in [266., 344., 688., 1000.] {
            let mut sheet = Sheet::default();
            sheet.set_search_open(true);
            sheet.search_progress(now, false, physical_span);
            let settled = now + Duration::from_millis(650);
            assert_eq!(
                sheet.search_progress(settled, false, physical_span),
                (1., false)
            );
            sheet.set_search_open(false);
            sheet.search_progress(settled, false, physical_span);
            assert_eq!(
                sheet.search_progress(settled + Duration::from_millis(650), false, physical_span),
                (0., false)
            );
        }
    }

    #[test]
    fn reduced_motion_disclosure_changes_without_requesting_frames() {
        let now = Instant::now();
        let mut sheet = Sheet::default();
        sheet.set_search_open(true);
        assert_eq!(sheet.search_progress(now, true, 472.), (1., false));
        sheet.set_search_open(false);
        assert_eq!(sheet.search_progress(now, true, 472.), (0., false));
    }

    #[test]
    fn reopening_the_fading_picker_keeps_its_position_and_velocity() {
        let now = Instant::now();
        let mut sheet = Sheet::default();
        sheet.open(true);
        sheet.close();
        sheet.advance(now, false);
        sheet.advance(now + Duration::from_millis(50), false);
        let position = sheet.y;
        let velocity = sheet.velocity;
        assert!(position > 0. && sheet.opacity() < 1.);
        sheet.open(false);
        assert_eq!(sheet.y, position);
        assert_eq!(sheet.velocity, velocity);
        assert!(!sheet.closing);
        assert!(sheet.visible);
    }

    #[test]
    fn sheet_rests_and_releases_its_input_barrier() {
        let mut s = Sheet::default();
        s.open(false);
        let now = Instant::now();
        for i in 0..100 {
            s.advance(now + Duration::from_millis(i * 16), false);
        }
        assert!(s.visible && s.y == 0.);
        s.close();
        for i in 100..200 {
            s.advance(now + Duration::from_millis(i * 16), false);
        }
        assert!(!s.visible);
        s.open(true);
        assert!(!s.advance(now, true));
        assert!(s.visible && s.y == 0.);
    }
}
