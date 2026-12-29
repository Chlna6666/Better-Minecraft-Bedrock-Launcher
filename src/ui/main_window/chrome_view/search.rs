use super::*;
use crate::ui::components::{button::selectable, dialog, icon::themed_icon, input::Input, modal};
use crate::ui::navigation::{self, RouteTarget};
use crate::ui::views::manage::state::ManageTab;
use crate::ui::views::settings::state::SettingsTab;

#[derive(Clone)]
pub(super) enum Action {
    Route(RouteTarget),
    Instance {
        folder: SharedString,
        path: SharedString,
    },
    Setting(SettingsTab),
    Import,
    Guide,
    Logs,
    Replay,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum Group {
    Pages,
    Instances,
    Actions,
}

impl Group {
    fn label(self) -> SharedString {
        match self {
            Self::Pages => t!("GlobalSearch.pages"),
            Self::Instances => t!("GlobalSearch.instances"),
            Self::Actions => t!("GlobalSearch.actions"),
        }
    }
}

struct ResultRow {
    group: Group,
    action: Action,
    icon: &'static str,
    title: SharedString,
    detail: Option<SharedString>,
}

impl ResultRow {
    fn new(group: Group, action: Action, icon: &'static str, title: SharedString) -> Self {
        Self {
            group,
            action,
            icon,
            title,
            detail: None,
        }
    }

    fn matches(&self, query: &str) -> bool {
        matches_text(self.title.as_ref(), self.detail.as_deref(), query)
    }
}

fn matches_text(title: &str, detail: Option<&str>, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let title = title.to_lowercase();
    let detail = detail.map(str::to_lowercase);
    query.split_whitespace().all(|part| {
        title.contains(part) || detail.as_ref().is_some_and(|detail| detail.contains(part))
    })
}

fn move_index(current: usize, delta: isize, len: usize) -> Option<usize> {
    (len != 0).then(|| {
        current
            .min(len - 1)
            .saturating_add_signed(delta)
            .min(len - 1)
    })
}

fn result_child_index(rows: &[ResultRow], index: usize) -> usize {
    let prefix = &rows[..=index];
    // Result rows and category headings are direct scroll-container children.
    index
        + 1
        + prefix
            .windows(2)
            .filter(|pair| pair[0].group != pair[1].group)
            .count()
}

impl AppChromeView {
    pub(super) fn reset_search_results(&mut self) {
        self.search_highlight = 0;
        self.search_scroll.set_offset(point(px(0.), px(0.)));
    }

    fn search_results(&self, cx: &App) -> Vec<ResultRow> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let mut rows = Vec::new();
        for (route, icon, title) in chrome::destinations() {
            let mut page = ResultRow::new(Group::Pages, Action::Route(route.clone()), icon, title);
            page.detail = Some(match route {
                RouteTarget::Builtin(AppRoute::Home) => t!("Dock.home"),
                RouteTarget::Builtin(AppRoute::Manage) => t!("Dock.instances"),
                RouteTarget::Builtin(AppRoute::Download) => t!("Sidebar.download"),
                RouteTarget::Tools => t!("Sidebar.tools"),
                _ => t!("TopNav.preferences"),
            });
            rows.push(page);
        }
        rows.extend([
            ResultRow::new(
                Group::Pages,
                Action::Route(RouteTarget::Builtin(AppRoute::Tasks)),
                lucide_gpui::icon!(activity),
                t!("Tasks.nav_title"),
            ),
            ResultRow::new(
                Group::Pages,
                Action::Route(RouteTarget::Builtin(AppRoute::Account)),
                lucide_gpui::icon!(circle_user_round),
                t!("Auth.manage_accounts"),
            ),
        ]);
        for (tab, icon, label) in [
            (
                SettingsTab::Customization,
                lucide_gpui::icon!(palette),
                t!("Settings.tabs.customization"),
            ),
            (
                SettingsTab::Game,
                lucide_gpui::icon!(gamepad_2),
                t!("SettingsOverview.game_title"),
            ),
            (
                SettingsTab::Compatibility,
                lucide_gpui::icon!(gamepad_2),
                t!("Settings.compatibility"),
            ),
            (
                SettingsTab::Storage,
                lucide_gpui::icon!(hard_drive),
                t!("Settings.tabs.storage"),
            ),
            (
                SettingsTab::Plugins,
                lucide_gpui::icon!(blocks),
                t!("Settings.tabs.plugins"),
            ),
            (
                SettingsTab::About,
                lucide_gpui::icon!(info),
                t!("Settings.tabs.about"),
            ),
        ] {
            rows.push(ResultRow::new(
                Group::Pages,
                Action::Setting(tab),
                icon,
                label,
            ));
        }

        if let Some(manage) = cx.try_global::<ManagePageState>() {
            rows.extend(manage.versions.iter().map(|instance| {
                let mut result = ResultRow::new(
                    Group::Instances,
                    Action::Instance {
                        folder: instance.folder.clone(),
                        path: instance.path.clone(),
                    },
                    lucide_gpui::icon!(box),
                    instance.display_name(),
                );
                result.detail = Some(instance.subtitle());
                result
            }));
        }

        rows.extend([
            ResultRow::new(
                Group::Actions,
                Action::Import,
                lucide_gpui::icon!(upload),
                t!("Library.import"),
            ),
            ResultRow::new(
                Group::Actions,
                Action::Guide,
                lucide_gpui::icon!(compass),
                t!("GlobalSearch.guide"),
            ),
            ResultRow::new(
                Group::Actions,
                Action::Logs,
                lucide_gpui::icon!(scroll_text),
                t!("LauncherSettings.logs.title"),
            ),
        ]);
        if !self.reduced && cx.global::<SettingsPageState>().show_launch_animation {
            rows.push(ResultRow::new(
                Group::Actions,
                Action::Replay,
                lucide_gpui::icon!(play),
                t!("GlobalSearch.replay"),
            ));
        }
        rows.retain(|row| row.matches(&query));
        rows
    }

    pub(super) fn highlighted_search_action(&self, cx: &App) -> Option<Action> {
        let results = self.search_results(cx);
        let index = move_index(self.search_highlight, 0, results.len())?;
        results.into_iter().nth(index).map(|row| row.action)
    }

    pub(super) fn activate_search(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            Action::Route(target) => navigation::navigate_target(cx, target),
            Action::Instance { folder, path } => {
                let (selected, field) = cx.update_global(|state: &mut ManagePageState, _| {
                    if !state.select(&folder, &path) {
                        return (false, None);
                    }
                    state.enter_from_home = false;
                    state.select_tab(ManageTab::Overview);
                    state.search_query = SharedString::default();
                    (true, state.search_input.clone())
                });
                if selected {
                    if let Some(field) = field {
                        field.update(cx, |field, cx| field.set_text("", cx));
                    }
                    navigation::set_route(cx, AppRoute::Manage);
                }
            }
            Action::Setting(tab) => {
                crate::ui::views::settings::select_page(tab, cx);
                navigation::set_route(cx, AppRoute::Settings);
            }
            Action::Import => {
                close(cx);
                crate::ui::views::manage::pick_version_package(window, cx);
            }
            Action::Guide => {
                close(cx);
                crate::ui::onboarding::reopen(cx);
            }
            Action::Logs => {
                close(cx);
                crate::ui::views::settings::open_log_settings(cx);
            }
            Action::Replay => crate::ui::main_window::replay_startup_preview(cx),
        }
    }

    pub(super) fn search_panel(&self, c: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let matches = self.search_results(cx);
        let current = move_index(self.search_highlight, 0, matches.len());
        let mut list = div()
            .id("global-search-results")
            .w_full()
            .min_h(px(0.))
            .flex_shrink()
            .flex()
            .flex_col()
            .gap(px(2.))
            .overflow_y_scroll()
            .track_scroll(&self.search_scroll);
        if matches.is_empty() {
            list = list.child(
                center()
                    .h(px(76.))
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(t!("Dock.no_matches")),
            );
        }
        let mut group = None;
        for (i, result) in matches.into_iter().enumerate() {
            if group != Some(result.group) {
                group = Some(result.group);
                list = list.child(
                    div()
                        .flex_none()
                        .pt(px(6.))
                        .pb(px(3.))
                        .px(px(8.))
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.text_secondary)
                        .child(result.group.label()),
                );
            }
            let action = result.action;
            let visible_detail = result.detail.filter(|_| result.group == Group::Instances);
            list = list.child(
                selectable(c, ("global-search-result", i))
                    .min_w(px(0.))
                    .h(px(if visible_detail.is_some() { 42. } else { 36. }))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .px(px(9.))
                    .rounded(px(9.))
                    .text_size(px(13.))
                    .when(current == Some(i), |row| row.bg(c.surface))
                    .child(themed_icon(result.icon, 16., c.text_primary))
                    .child(
                        v_stack()
                            .min_w(px(0.))
                            .flex_1()
                            .child(div().min_w(px(0.)).truncate().child(result.title))
                            .when_some(visible_detail, |label, detail| {
                                label.child(
                                    div()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(px(11.))
                                        .line_height(px(14.))
                                        .text_color(c.text_secondary)
                                        .child(detail),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_search(action.clone(), window, cx)
                    })),
            );
        }
        let panel = dialog::container(c, px(472.))
            .occlude()
            .child(dialog::title_bar(c, t!("GlobalSearch.title"), close))
            .child(
                v_stack()
                    .min_h(px(0.))
                    .flex_shrink()
                    .gap(px(12.))
                    .px(px(24.))
                    .pb(px(18.))
                    .child(
                        Input::new(&self.search)
                            .w_full()
                            .h(px(38.))
                            .cleanable(true)
                            .prefix(themed_icon(
                                lucide_gpui::icon!(search),
                                16.,
                                c.text_secondary,
                            )),
                    )
                    .child(list),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => -1,
                    "down" => 1,
                    _ => return,
                };
                let results = this.search_results(cx);
                if let Some(next) = move_index(this.search_highlight, delta, results.len()) {
                    this.search_highlight = next;
                    this.search_scroll
                        .scroll_to_item(result_child_index(&results, next));
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        self.layer(modal::backdrop_surface(c.backdrop))
            .flex()
            .items_center()
            .justify_center()
            .px(px(16.))
            .child(panel)
    }
}

fn close(cx: &mut App) {
    chrome::show(Panel::Closed, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn search_matches_name_and_version_but_not_unknown_terms() {
        assert!(matches_text("彩色实验", Some("1.26.40 · GDK"), "实验 1.26"));
        assert!(matches_text("Library", None, "lib"));
        assert!(!matches_text("Library", None, "lib missing"));
    }

    #[::core::prelude::v1::test]
    fn search_highlight_does_not_leave_visible_results() {
        assert_eq!(move_index(0, -1, 0), None);
        assert_eq!(move_index(0, -1, 8), Some(0));
        assert_eq!(move_index(5, 1, 6), Some(5));
        assert_eq!(move_index(10, 0, 2), Some(1));
    }
}
