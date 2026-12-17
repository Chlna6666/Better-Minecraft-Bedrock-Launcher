use super::*;
use crate::ui::components::{button::command, icon::themed_icon, instance};
use crate::ui::navigation;

#[derive(Default)]
pub(super) struct Sheet {
    pub(super) visible: bool,
    closing: bool,
    y: f32,
    velocity: f32,
    last: Option<Instant>,
    detent_motion: Option<crate::ui::animation::SpringValue>,
    revealed_selection: bool,
    scroll: UniformListScrollHandle,
}

const SHEET_HEAD: f32 = 59.;
const SHEET_FOOT: f32 = 65.;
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
    let space = (h * 0.90 - SHEET_HEAD - SHEET_FOOT - SHEET_BORDER).max(row_height);
    let rows = len
        .max(1)
        .min(SHEET_MAX_ROWS)
        .min((space / row_height).floor() as usize);
    LaunchSheetSize {
        width: 472_f32.min((w * 0.94).max(1.)),
        height: SHEET_HEAD + SHEET_FOOT + SHEET_BORDER + rows as f32 * row_height,
        rows,
    }
}

impl Sheet {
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

    pub(super) fn launch_sheet(
        &mut self,
        c: &ThemeColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = cx.global::<ManagePageState>();
        let len = state.versions.len();
        let size = launch_sheet_size(window.viewport_size(), len);
        let now = window.animation_time();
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
        let height = detent_sample.value;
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
        let head = crate::ui::components::dialog::title_bar(c, t!("Dock.select"), close);
        let list = if len == 0 {
            center()
                .h(instance::LAUNCHER_ROW_HEIGHT)
                .px(px(12.))
                .child(state.error.clone().unwrap_or_else(|| {
                    if state.loading {
                        t!("common.loading")
                    } else {
                        t!("common.no_installed")
                    }
                }))
                .into_any_element()
        } else {
            let selected = state.selected_folder.clone();
            if !self.sheet.revealed_selection {
                self.sheet.revealed_selection = true;
                if let Some(index) = state
                    .versions
                    .iter()
                    .position(|entry| selected.as_ref() == Some(&entry.folder))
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
                    uniform_list_each("launch-items", len, move |index, _, _| {
                        let entry = &versions[index];
                        instance::switch_row(
                            &colors,
                            entry,
                            selected.as_ref() == Some(&entry.folder),
                            index > 0,
                        )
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
