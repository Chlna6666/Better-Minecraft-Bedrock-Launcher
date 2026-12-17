use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use super::catalog;
use crate::downloads::verified;
use crate::plugins::{registry, runtime};
use crate::tasks::task_manager::wait_for_task;
use crate::ui::components::button::{primary_button, secondary_button};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::markdown::{
    Document, parse_document, render_document,
};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::components::toast;
use crate::ui::components::{plugin_icon, plugin_install, plugin_project as project};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;

use super::state::{DownloadPageState, DownloadTab, ResourceViewMode};

const LIST_PAGE_SIZE: usize = 7;

#[derive(Default)]
pub(super) struct State {
    catalog: Option<registry::Catalog>,
    pub(super) loading: bool,
    pub(super) sort_by_version: bool,
    pub(super) sort_by_name: bool,
    category: Option<&'static str>,
    publisher: Option<&'static str>,
    error: Option<String>,
    installing: BTreeSet<String>,
    scroll: ScrollHandle,
    measured_page: Option<(ResourceViewMode, usize)>,
    resize_anchor: Option<usize>,
    details: Option<Details>,
    review: Option<InstallReview>,
    review_revision: u64,
}

use project::Section as ProjectSection;

#[derive(Clone)]
struct ReviewedPackage {
    path: PathBuf,
    sha256: String,
    manifest: Arc<crate::plugins::manifest::PluginManifest>,
}

struct InstallReview {
    plugin: registry::Plugin,
    result: Option<Result<ReviewedPackage, String>>,
    task: Option<tokio::task::AbortHandle>,
}

impl Drop for InstallReview {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() { task.abort(); }
    }
}

struct Details {
    section: ProjectSection,
    plugin: registry::Plugin,
    readme: Readme,
    package: Option<Arc<registry::ProjectPackage>>,
    load: Option<tokio::task::AbortHandle>,
}

impl DownloadPageState {
    pub(crate) fn plugin_install_review_revision(&self) -> Option<u64> {
        (self.tab == DownloadTab::Plugin && self.plugin_catalog.review.is_some())
            .then_some(self.plugin_catalog.review_revision)
    }

    pub(crate) fn plugin_details_open(&self) -> bool {
        self.tab == DownloadTab::Plugin && self.plugin_catalog.details.is_some()
    }

}

impl State {
    pub(super) fn has_error(&self) -> bool {
        self.error.is_some()
    }

    pub(super) fn has_filters(&self) -> bool {
        self.sort_by_version || self.sort_by_name || self.category.is_some() || self.publisher.is_some()
    }

    pub(super) fn reset_filters(&mut self) {
        self.sort_by_version = false;
        self.sort_by_name = false;
        self.category = None;
        self.publisher = None;
    }

    pub(super) fn dismiss_details(&mut self) {
        self.details = None;
        self.review = None;
    }
}

enum Readme {
    Loading,
    Ready(Document),
    Empty,
    Error(String),
    Incompatible(String),
}

impl Drop for Details {
    fn drop(&mut self) {
        if let Some(load) = &self.load {
            load.abort();
        }
    }
}

pub(crate) fn load(cx: &mut App, refresh: bool) {
    let previous = cx.update_global(|state: &mut DownloadPageState, _| {
        let state = &mut state.plugin_catalog;
        if state.loading || (!refresh && (state.catalog.is_some() || state.error.is_some())) {
            return None;
        }
        state.loading = true;
        state.error = None;
        Some(state.catalog.clone().unwrap_or_default())
    });
    let Some(previous) = previous else { return };
    cx.spawn(async move |cx| {
        let result = match crate::tasks::runtime::spawn_io(registry::catalog(previous)) {
            Ok(job) => job
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result),
            Err(error) => Err(error),
        };
        let _ = cx.update_global(|state: &mut DownloadPageState, _| {
            state.plugin_catalog.loading = false;
            match result {
                Ok(catalog) => state.plugin_catalog.catalog = Some(catalog),
                Err(error) => state.plugin_catalog.error = Some(error),
            }
        });
    })
    .detach();
}

pub(super) fn category_picker(c: &ThemeColors, s: &DownloadPageState) -> crate::ui::components::dropdown::Dropdown {
    use crate::ui::components::dropdown::{Dropdown, DropdownOption};
    let categories = [None, Some("multiplayer"), Some("worlds"), Some("tools")];
    let labels = [t!("common.all"), t!("Catalog.multiplayer"), t!("Catalog.worlds"), t!("Catalog.tools")];
    let selected = categories.iter().position(|id| *id == s.plugin_catalog.category).unwrap_or(0);
    Dropdown::new("plugin-category", c, px(96.), labels[selected].clone(),
        labels.into_iter().map(DropdownOption::from).collect(), selected, true,
        move |i, _, cx| {
            let Some(&category) = categories.get(i) else { return; };
            cx.update_global(|s: &mut DownloadPageState, _| {
                if s.plugin_catalog.category != category {
                    s.plugin_catalog.category = category;
                    s.set_page_index(0);
                }
            });
        }).with_height(px(super::toolbar::CONTROL_HEIGHT)).flat_trigger()
}

pub(super) fn publisher_picker(c: &ThemeColors, s: &DownloadPageState) -> crate::ui::components::dropdown::Dropdown {
    use crate::ui::components::dropdown::{Dropdown, DropdownOption};
    let ids = [None, Some("official"), Some("verified"), Some("community")];
    let labels = [
        t!("DownloadPage.catalog_publisher"), t!("DownloadPage.plugins_official"),
        t!("DownloadPage.plugins_verified"), t!("DownloadPage.plugins_community"),
    ];
    let index = ids.iter().position(|id| *id == s.plugin_catalog.publisher).unwrap_or_default();
    Dropdown::new("plugin-publisher", c, px(100.), labels[index].clone(),
        labels.into_iter().map(DropdownOption::from).collect(), index, true,
        move |i, _, cx| {
            let Some(&publisher) = ids.get(i) else { return; };
            cx.update_global(|s: &mut DownloadPageState, _| {
                if s.plugin_catalog.publisher != publisher {
                    s.plugin_catalog.publisher = publisher;
                    s.set_page_index(0);
                }
            });
        }).with_height(px(super::toolbar::CONTROL_HEIGHT)).flat_trigger()
}

fn filtered_catalog(state: &DownloadPageState) -> impl Iterator<Item = &registry::Plugin> {
    let query = state.search_query.trim().to_lowercase();
    state.plugin_catalog
        .catalog
        .iter()
        .flat_map(|catalog| catalog.plugins.iter())
        .filter(move |plugin| state.plugin_catalog.category.is_none_or(|category| plugin.category.as_deref() == Some(category)))
        .filter(move |plugin| state.plugin_catalog.publisher.is_none_or(|publisher| {
            let status = match plugin.status.as_str() {
                "official" => "official",
                "verified" => "verified",
                _ => "community",
            };
            publisher == status
        }))
        .filter(move |plugin| {
            query.is_empty()
                || [
                    &plugin.name,
                    &plugin.id,
                    &plugin.publisher,
                    &plugin.description,
                    &plugin.version,
                ]
                .into_iter()
                .any(|value| value.to_lowercase().contains(&query))
        })
}

impl State {
    fn page_size(&self) -> usize {
        self.measured_page.map_or(LIST_PAGE_SIZE, |(_, size)| size)
    }

    fn reflow(&mut self, page: usize, mode: ResourceViewMode, size: usize) -> usize {
        // Use the same item through consecutive resize events instead of
        // repeatedly rounding down to the next page boundary.
        let previous = self.page_size();
        let anchor = self.resize_anchor
            .filter(|&index| page != 0 && index / previous == page)
            .unwrap_or_else(|| page.saturating_mul(previous));
        self.measured_page = Some((mode, size));
        self.resize_anchor = Some(anchor);
        anchor / size
    }
}

// The registry is already local. Resize by whole rows, without refetching, and
// retain the item at the start of the old page when the column count changes.
fn observe_capacity(mode: ResourceViewMode) -> BoundsObserver {
    bounds_observer(move |bounds, window, cx| {
        if bounds.size.height <= px(0.) || bounds.size.width <= px(0.) { return; }
        let size = match mode {
            ResourceViewMode::List => LIST_PAGE_SIZE,
            ResourceViewMode::Grid => catalog::grid_capacity(window.viewport_size().width, bounds.size.height),
        };
        let measured = Some((mode, size));
        if cx.global::<DownloadPageState>().plugin_catalog.measured_page == measured { return; }
        cx.defer(move |cx| {
            let state = cx.global::<DownloadPageState>();
            if state.tab != DownloadTab::Plugin || state.plugin_details_open()
                || state.catalog_view_modes[DownloadTab::Plugin.index()] != mode
                || state.plugin_catalog.measured_page == measured
            { return; }
            cx.update_global(|state: &mut DownloadPageState, _| {
                let page = state.plugin_catalog.reflow(state.page_index, mode, size);
                state.set_page_index(page);
                state.plugin_catalog.scroll.set_offset(point(px(0.), px(0.)));
            });
        });
    }).absolute().inset_0()
}

pub(super) fn render_panel(
    colors: &ThemeColors,
    window: &mut Window,
    cx: &App,
    image_cache: &Entity<BoundedImageCache>,
) -> AnyElement {
    let details = cx.global::<DownloadPageState>().plugin_details_open();
    let enter = crate::ui::animation::section_entrance(
        window, "plugin-catalog-route", usize::from(details),
        crate::ui::animation::SectionMotion {
            travel: 11., from_opacity: 1., duration: std::time::Duration::from_millis(205),
        },
    );
    let body = render_project(colors, window, cx)
        .unwrap_or_else(|| render(colors, cx, image_cache, window).into_any_element());
    enter(body)
}

fn render(
    colors: &ThemeColors,
    cx: &App,
    image_cache: &Entity<BoundedImageCache>,
    window: &Window,
) -> Div {
    let state = cx.global::<DownloadPageState>();
    let width = window.viewport_size().width;
    let registry = &state.plugin_catalog;
    let mut entries: Vec<_> = filtered_catalog(state).collect();
    if registry.sort_by_version {
        entries.sort_by_cached_key(|p| std::cmp::Reverse(semver::Version::parse(&p.version).ok()));
    } else if registry.sort_by_name {
        entries.sort_by_cached_key(|p| p.name.to_lowercase());
    } else {
        entries.sort_by_key(|p| std::cmp::Reverse(p.package_download_count));
    }
    let capacity = registry.page_size();
    let pages = entries.len().div_ceil(capacity).max(1);
    let page = state.page_index.min(pages - 1);
    let mode = state.catalog_view_modes[DownloadTab::Plugin.index()];
    let mut list = div()
        .id(("plugin-catalog", page * 2 + mode as usize))
        .overflow_y_scrollbar()
        .track_scroll(&registry.scroll)
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .scrollbar_width(px(0.));
    if registry.catalog.is_none() && registry.error.is_none() {
        return catalog::loading_catalog("plugins-loading", colors, mode, width, capacity);
    }
    if entries.is_empty() {
        let message = registry.error.as_ref().map_or_else(
            || t!("DownloadPage.plugins_empty"),
            |error| t!("DownloadPage.load_error", error = error),
        );
        list = list.child(
            div()
                .flex_1()
                .min_h(px(120.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(
                    svg()
                        .path(lucide_gpui::icon!(plug))
                        .size(px(28.))
                        .text_color(colors.text_muted),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(colors.text_secondary)
                        .child(message),
                )
                .when(registry.error.is_some(), |this| {
                    this.child(
                        secondary_button(colors, "plugins-retry", t!("common.retry"))
                            .on_click(|_, _, cx| load(cx, true)),
                    )
                }),
        );
    }
    let first = page * capacity;
    list = list.child(catalog::layout_items(
        mode, catalog::grid_columns(width),
        entries[first..].iter().take(capacity).map(|plugin|
            catalog_row(mode, width <= px(760.), colors, image_cache, plugin).into_any_element()
        ),
    ));
    let mut panel = v_stack()
        .size_full()
        .min_h(px(0.))
        .child(div().relative().flex_1().min_h(px(0.))
            .child(catalog::present_page_turn(list, state, window, page))
            .child(observe_capacity(mode)));
    if !entries.is_empty()
        && let Some(error) = &registry.error
    {
        panel = panel.child(super::loading::refresh_error(
            colors,
            t!("DownloadPage.load_error", error = error),
        ));
    }
    panel
        .child(catalog::Page::known(page, capacity, entries.len()).footer(colors, set_page, cx, width))
}

fn catalog_row(
    mode: ResourceViewMode,
    compact: bool,
    c: &ThemeColors,
    image_cache: &Entity<BoundedImageCache>,
    plugin: &registry::Plugin,
) -> Stateful<Div> {
    let entry = plugin.clone();
    let kind = match plugin.category.as_deref() {
        Some("multiplayer") => t!("Catalog.multiplayer"),
        Some("worlds") => t!("Catalog.worlds"),
        Some("tools") => t!("Catalog.tools"),
        Some(category) if !category.is_empty() => SharedString::from(category.to_owned()),
        _ => t!("DownloadPage.tab_plugins"),
    };
    let verified = matches!(plugin.status.as_str(), "official" | "verified");
    let metadata = format!("{} · {} · v{}", plugin.publisher, kind, plugin.version);
    if mode == ResourceViewMode::Grid {
        let details = entry.clone();
        let action = secondary_button(
            c, SharedString::from(format!("plugin-details-{}", plugin.id)), t!("Catalog.details"),
        ).h(px(31.)).rounded_full().on_click(move |_, _, cx| {
            cx.stop_propagation();
            open_details(cx, details.clone());
        });
        let stats = h_stack().items_center().gap(px(8.))
            .children(verified.then(|| themed_icon(lucide_gpui::icon!(badge_check), 15., c.accent_text)))
            .children(package_downloads(c, plugin, true)).children(github_stars(c, plugin, true));
        return catalog::item_for(
            mode, c, SharedString::from(format!("plugin-grid-{}", plugin.id)),
            icon(c, image_cache, plugin), plugin.name.clone().into(), metadata.into(), stats, action,
        ).on_click(move |_, _, cx| open_details(cx, entry.clone()));
    }
    let name = h_stack().flex_1().min_w(px(0.)).gap(px(if compact { 10. } else { 14. })).items_center()
        .child(center().size(px(38.)).flex_none().child(icon(c, image_cache, plugin)))
        .child(v_stack().flex_1().min_w(px(0.)).gap(px(4.))
            .child(div().flex().min_w(px(0.))
                .when(compact, |row| row.flex_col().gap(px(1.)))
                .when(!compact, |row| row.items_baseline().gap(px(9.)))
                .child(h_stack().min_w(px(0.)).gap(px(5.)).items_center()
                    .child(div().min_w(px(0.)).truncate().text_size(px(14.)).line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM).child(plugin.name.clone()))
                    .when(verified, |title| title.child(svg().path(lucide_gpui::icon!(badge_check))
                        .size(px(14.)).flex_none().text_color(c.accent_text))))
                .child(div().min_w(px(0.)).truncate().text_size(px(12.)).line_height(px(16.))
                    .text_color(c.text_secondary).child(metadata)))
            .child(div().truncate().text_size(px(13.)).line_height(px(18.)).text_color(c.text_secondary)
                .child(super::common::sanitize_single_line(&plugin.description))));
    let stats = h_stack().items_center().gap(px(10.))
        .children(package_downloads(c, plugin, true))
        .children(github_stars(c, plugin, true));
    let action = secondary_button(
        c,
        SharedString::from(format!("plugin-details-{}", plugin.id)),
        t!("Catalog.details"),
    )
    .debug_selector(|| format!("plugin-action-{}", plugin.id))
    .h(px(31.))
    .rounded_full()
    .text_color(c.accent_text)
    .on_click({
        let entry = entry.clone();
        move |_, _, cx| {
            cx.stop_propagation();
            open_details(cx, entry.clone());
        }
    });
    let hover = c.surface;
    h_stack().w_full().h(px(catalog::DISCOVERY_ROW_HEIGHT)).flex_none().px(px(10.)).gap(px(if compact { 10. } else { 14. }))
        .items_center().border_b_1().border_color(c.border)
        .child(name).children((!compact).then_some(stats)).child(action)
    .id(SharedString::from(format!("catalog-row-{}", plugin.id)))
    .debug_selector(|| format!("catalog-row-{}", plugin.id))
    .cursor_pointer()
    .hover(move |s| s.bg(hover))
    .on_click(move |_, _, cx| open_details(cx, entry.clone()))
}

fn package_downloads(
    colors: &ThemeColors,
    plugin: &registry::Plugin,
    compact: bool,
) -> Option<Div> {
    // The registry counts .bmcblx packages across releases, not platform-specific
    // native DLL/SO/dylib assets. Do not present this as unique installations.
    let count =
        crate::ui::views::download::common::format_count(plugin.package_download_count? as f64);
    Some(
        div()
            .debug_selector(|| format!("plugin-downloads-{}", plugin.id))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(px(11.))
            .text_color(colors.text_secondary)
            .whitespace_nowrap()
            .child(crate::ui::components::icon::themed_icon(
                lucide_gpui::icon!(download),
                12.0,
                colors.text_muted,
            ))
            .child(if compact {
                count
            } else {
                t!("DownloadPage.plugins_downloads", count = count)
            }),
    )
}

fn github_stars(colors: &ThemeColors, plugin: &registry::Plugin, compact: bool) -> Option<Div> {
    let count = crate::ui::views::download::common::format_count(plugin.github_star_count? as f64);
    Some(
        div()
            .debug_selector(|| format!("plugin-stars-{}", plugin.id))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(px(11.))
            .text_color(colors.text_secondary)
            .whitespace_nowrap()
            .child(crate::ui::components::icon::themed_icon(
                lucide_gpui::icon!(star),
                12.0,
                colors.text_muted,
            ))
            .child(if compact {
                count
            } else {
                t!("DownloadPage.plugins_stars", count = count)
            }),
    )
}

fn icon(
    colors: &ThemeColors,
    image_cache: &Entity<BoundedImageCache>,
    plugin: &registry::Plugin,
) -> AnyElement {
    let icon = plugin
        .icon
        .as_ref()
        .and_then(|icon| icon.url(&plugin.id))
        .map(|url| img(url).image_cache(image_cache));
    plugin_icon::render(colors, px(34.), icon)
}

fn channel(plugin: &registry::Plugin) -> SharedString {
    match plugin.status.as_str() {
        "official" => t!("DownloadPage.plugins_official"),
        "verified" => t!("DownloadPage.plugins_verified"),
        _ => t!("DownloadPage.plugins_community"),
    }
}
fn plugin_metadata(plugin: &registry::Plugin, local: Option<&str>) -> String {
    let version = match local {
        Some(current) => format!("v{current} → v{}", plugin.version),
        None => format!("v{}", plugin.version),
    };
    format!("{} · {} · {version}", plugin.publisher, channel(plugin))
}

fn format_project_count(value: u64) -> SharedString {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.bytes().enumerate() {
        if i != 0 && (digits.len() - i) % 3 == 0 { out.push(','); }
        out.push(char::from(digit));
    }
    out.into()
}

fn select_section(id: &str, section: ProjectSection, cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        if state.tab == DownloadTab::Plugin
            && let Some(details) = state.plugin_catalog.details.as_mut()
            && details.plugin.id == id
        {
            details.section = section;
        }
    });
}

fn render_project(
    colors: &ThemeColors, window: &mut Window, cx: &App,
) -> Option<AnyElement> {
    let state = cx.global::<DownloadPageState>();
    if state.tab != DownloadTab::Plugin { return None; }
    let details = state.plugin_catalog.details.as_ref()?;
    let plugin = &details.plugin;
    let install_target = plugin.clone();
    let installed = runtime::plugin_manifest_snapshot(cx, &plugin.id);
    let current = installed.as_ref().is_some_and(|manifest| {
        manifest.version == plugin.version
            || semver::Version::parse(&manifest.version).ok()
                .zip(semver::Version::parse(&plugin.version).ok())
                .is_some_and(|(local, remote)| local >= remote)
    });
    let busy = state.plugin_catalog.installing.contains(&plugin.id);
    let compatible = !matches!(&details.readme, Readme::Incompatible(_))
        && crate::plugins::manifest::validate_plugin_id(&plugin.id).is_ok();
    let label = if !compatible { t!("DownloadPage.plugins_incompatible") }
        else if busy { t!("DownloadPage.plugins_installing") }
        else if current { t!("PluginSettings.market_manage") }
        else if installed.is_some() { t!("DownloadPage.plugins_update") }
        else { t!("DownloadPage.plugins_install") };
    let control = project::action(colors, label, if current { lucide_gpui::icon!(settings) }
        else { lucide_gpui::icon!(download) }, !busy && compatible,
        move |_, cx| {
            if current {
                crate::ui::views::settings::open_installed_plugin(cx, install_target.id.clone().into());
            } else { review_install(cx, install_target.clone()); }
        });
    let image_cache = state.mod_image_cache.as_ref().and_then(|cache| cache.upgrade());
    let image = plugin.icon.as_ref().and_then(|icon| icon.url(&plugin.id)).map(|url| {
        let image = img(url);
        match &image_cache { Some(cache) => image.image_cache(cache), None => image }
    });
    let width = window.viewport_size().width;
    let local = installed.as_ref().map_or_else(|| t!("PluginSettings.project_not_installed"),
        |manifest| manifest.version.clone().into());
    let package = details.package.as_deref();
    let api_version = match &details.readme {
        Readme::Incompatible(required) => required.clone().into(),
        _ => package.map_or_else(|| "—".into(), |p| p.manifest.api_version.clone().into()),
    };
    let id = plugin.id.clone();
    let content = match details.section {
        ProjectSection::Overview => {
            let mut facts = vec![
                (t!("PluginSettings.project_local_version"), local),
            ];
            // An unread package has unknown platform restrictions, not a
            // declaration of support for this machine.
            if package.is_some() || matches!(&details.readme, Readme::Incompatible(_)) {
                facts.push((t!("PluginSettings.market_api"), api_version));
            }
            if package.is_some() {
                facts.push((t!("PluginSettings.market_platform"), t!("PluginSettings.market_platform_unspecified")));
            }
            facts.push((t!("PluginSettings.project_id"), plugin.id.clone().into()));
            let info = project::Info {
                facts,
                downloads: plugin.package_download_count.map(format_project_count),
                stars: plugin.github_star_count.map(format_project_count),
            };
            project::overview(colors, width, project_readme(colors, details), plugin.tags.clone(), info,
                move |cx| select_section(&id, ProjectSection::Permissions, cx))
        }
        ProjectSection::Permissions => permission_section(colors, details),
        ProjectSection::Versions => {
            let mut facts = vec![
                (t!("PluginSettings.market_version"), plugin.version.clone().into()),
                (t!("PluginSettings.project_local_version"), local),
            ];
            if let Some(package) = package {
                facts.push((t!("PluginSettings.market_package"), package.filename.clone().into()));
                facts.push((t!("PluginSettings.market_size"), super::common::format(package.size).into()));
            }
            if package.is_some() || matches!(&details.readme, Readme::Incompatible(_)) {
                facts.push((t!("PluginSettings.market_api"), api_version));
            }
            let panel = v_stack().w_full().min_w(px(0.)).gap(px(12.))
                .child(project::versions(colors, facts));
            match &details.readme {
                Readme::Loading => panel.child(super::common::document_skeleton(colors, t!("common.loading"))),
                Readme::Error(error) => {
                    let retry = plugin.clone();
                    panel.items_start()
                        .child(div().text_size(px(13.)).text_color(colors.danger)
                            .child(crate::utils::log_privacy::redact_log_text(error).into_owned()))
                        .child(secondary_button(colors, "plugin-version-retry", t!("common.retry"))
                            .on_click(move |_, _, cx| load_details(cx, retry.clone(), ProjectSection::Versions)))
                }
                Readme::Incompatible(api) => panel.child(plugin_install::notice(colors,
                    t!("PluginSettings.market_incompatible_api", api = api.clone()))),
                _ => panel,
            }
        }
    };
    let id = plugin.id.clone();
    let back = project::back(colors, t!("CurseForge.back_to_list"))
        .on_click(|event, _, cx| { if event.standard_click() { close_details(cx); } });
    Some(project::page(colors, width, plugin.name.clone().into(), plugin.description.clone().into(),
        plugin_icon::render(colors, project::cover_size(width), image),
        control, plugin_metadata(plugin, None).into(), details.section, content, back, None,
        move |section, cx| select_section(&id, section, cx)).into_any_element())
}

fn permission_section(colors: &ThemeColors, details: &Details) -> Div {
    let Some(package) = details.package.as_deref() else {
        return if let Readme::Incompatible(_) = &details.readme {
            plugin_install::notice(colors, t!("DownloadPage.plugins_incompatible"))
        } else if let Readme::Error(_) = &details.readme {
            let plugin = details.plugin.clone();
            v_stack().items_start().gap(px(10.))
                .child(plugin_install::notice(colors, t!("PluginSettings.market_unavailable_permissions")))
                .child(secondary_button(colors, "plugin-permissions-retry", t!("common.retry"))
                    .on_click(move |_, _, cx| load_details(cx, plugin.clone(), ProjectSection::Permissions)))
        } else {
            super::common::document_skeleton(colors, t!("PluginSettings.market_loading_permissions"))
        };
    };
    use crate::ui::components::tooltip::Tooltip;
    let declared = &package.manifest.permissions;
    let text = |rules: &[String]| if rules.is_empty() { t!("PluginSettings.project_none") }
        else { rules.join("\n").into() };
    let capabilities = &package.manifest.capabilities;
    let names = capabilities.iter().map(|cap| capability_name(cap).to_string())
        .collect::<Vec<_>>().join(" · ");
    let capability_row = project::permission(colors, lucide_gpui::icon!(shield_check),
        t!("PluginSettings.review_capabilities"),
        if names.is_empty() { t!("PluginSettings.project_none") } else { names.into() })
        .id("plugin-project-capabilities")
        .when(!capabilities.is_empty(), |row| {
            let ids = capabilities.iter().map(|cap| cap.as_str()).collect::<Vec<_>>().join(" · ");
            Tooltip::new(ids).attach(row)
        });
    v_stack().w_full()
        .child(capability_row)
        .child(project::permission(colors, lucide_gpui::icon!(network),
            t!("PluginSettings.project_network"), text(&declared.network_allow)))
        .child(project::permission(colors, lucide_gpui::icon!(folder_open),
            t!("PluginSettings.project_resources"), text(&declared.resource_allow)))
        .child(project::permission(colors, lucide_gpui::icon!(external_link),
            t!("PluginSettings.project_external"), text(&declared.external_allow)))
        .when(!package.manifest.dependencies.is_empty(), |rows| {
            let dependencies = package.manifest.dependencies.iter()
                .map(|(id, constraint)| format!("{id}  {constraint}"))
                .collect::<Vec<_>>().join("\n");
            rows.child(project::permission(colors, lucide_gpui::icon!(blocks),
                t!("PluginSettings.review_dependencies"), dependencies.into()))
        })
}

// Remove only a plain, redundant project heading, once on the IO worker.
// Keep linked headings, meaningful subtitles and author-provided formatting.
fn project_document(name: &str, text: &str) -> Readme {
    use crate::ui::components::markdown::Block;
    let mut document = parse_document(text);
    if let Some(Block::Heading { level: 1, spans }) = document.blocks.first()
        && let [span] = spans.as_slice()
        && span.style == Default::default()
        && span.text.trim() == name.trim()
    {
        document.blocks.remove(0);
    }
    if document.blocks.is_empty() { Readme::Empty } else { Readme::Ready(document) }
}

fn project_readme(colors: &ThemeColors, details: &Details) -> Div {
    match &details.readme {
        Readme::Loading => super::common::document_skeleton(colors, t!("common.loading")),
        Readme::Ready(document) => div().w_full().min_w(px(0.))
            .child(render_document(document, colors, colors.bg.l < 0.5)),
        Readme::Empty => div().w_full().text_size(px(14.)).line_height(relative(1.9))
            .child(details.plugin.description.clone()),
        Readme::Incompatible(api) => v_stack().gap(px(8.))
            .child(div().text_size(px(14.)).child(details.plugin.description.clone()))
            .child(div().text_size(px(13.)).text_color(colors.danger)
                .child(t!("PluginSettings.market_incompatible_api", api = api.clone()))),
        Readme::Error(error) => {
            let plugin = details.plugin.clone();
            v_stack().items_start().gap(px(10.))
                .child(div().text_size(px(14.)).child(plugin.description.clone()))
                .child(div().text_size(px(12.)).text_color(colors.danger)
                    .child(crate::utils::log_privacy::redact_log_text(error).into_owned()))
                .child(secondary_button(colors, "plugin-readme-retry", t!("common.retry"))
                    .on_click(move |_, _, cx| open_details(cx, plugin.clone())))
        }
    }
}

fn open_details(cx: &mut App, plugin: registry::Plugin) {
    load_details(cx, plugin, ProjectSection::Overview);
}

fn load_details(cx: &mut App, plugin: registry::Plugin, section: ProjectSection) {
    let locale = cx.global::<I18n>().locale().code().to_owned();
    let id = plugin.id.clone();
    let version = plugin.version.clone();
    let name = plugin.name.clone();
    let job = crate::tasks::runtime::spawn_io(async move {
        registry::project(id, version, locale).await.map(|data| {
            let readme = data.readme.as_deref().filter(|text| !text.trim().is_empty())
                .map_or(Readme::Empty, |text| project_document(&name, text));
            (data, readme)
        })
    });
    let (readme, load) = match &job {
        Ok(job) => (Readme::Loading, Some(job.abort_handle())),
        Err(error) => (Readme::Error(error.clone()), None),
    };
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.plugin_catalog.details = Some(Details { section, plugin, readme, load, package: None });
    });
    let Ok(job) = job else { return; };
    let id = job.id();
    cx.spawn(async move |cx| {
        let (package, readme) = match job.await {
            Ok(Ok((package, readme))) => (Some(package), readme),
            Ok(Err(registry::ProjectError::ApiVersion(api))) => (None, Readme::Incompatible(api)),
            Ok(Err(registry::ProjectError::Unavailable(error))) => (None, Readme::Error(error)),
            Err(error) => (None, Readme::Error(error.to_string())),
        };
        let _ = cx.update_global(|state: &mut DownloadPageState, _| {
            if let Some(details) = state.plugin_catalog.details.as_mut()
                && details.load.as_ref().is_some_and(|load| load.id() == id)
            {
                details.package = package;
                details.readme = readme;
                details.load = None;
            }
        });
    }).detach();
}

pub(crate) fn close_details(cx: &mut App) -> bool {
    let state = cx.global::<DownloadPageState>();
    if !state.plugin_details_open() {
        return false;
    }
    cx.update_global(|state: &mut DownloadPageState, _| state.plugin_catalog.dismiss_details());
    true
}

pub(super) fn set_page(page: usize, cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        if state.tab == DownloadTab::Plugin {
            let previous = state.page_index;
            catalog::commit_page_turn(state, DownloadTab::Plugin, previous, page);
            state.plugin_catalog.resize_anchor = None;
            state.set_page_index(page);
            state.plugin_catalog.scroll.set_offset(point(px(0.), px(0.)));
        }
    });
}

fn review_install(cx: &mut App, plugin: registry::Plugin) {
    let id = plugin.id.clone();
    let version = plugin.version.clone();
    let job = crate::tasks::runtime::spawn_io(async move {
        let request = registry::package(&id, &version).await?;
        let sha256 = request.sha256.clone();
        let path = verified::fetch(request).await?;
        crate::tasks::runtime::blocking::run_io(move || {
            let manifest = crate::plugins::manifest::inspect_catalog_package(&path, &id, &version)
                .map_err(|error| error.to_string())?;
            Ok(ReviewedPackage { path, sha256, manifest: Arc::new(manifest) })
        }).await?
    });
    let ticket = cx.update_global(|state: &mut DownloadPageState, _| {
        let state = &mut state.plugin_catalog;
        state.review_revision = state.review_revision.wrapping_add(1);
        let result = job.as_ref().err().map(|error| Err(error.clone()));
        let task = job.as_ref().ok().map(|job| job.abort_handle());
        state.review = Some(InstallReview { plugin, result, task });
        state.review_revision
    });
    let Ok(job) = job else { return };
    cx.spawn(async move |cx| {
        let result = job.await.map_err(|error| error.to_string()).and_then(std::convert::identity);
        let _ = cx.update_global(|state: &mut DownloadPageState, _| {
            let state = &mut state.plugin_catalog;
            if state.review_revision == ticket && let Some(review) = state.review.as_mut() {
                review.task = None;
                review.result = Some(result);
                state.review_revision = state.review_revision.wrapping_add(1);
            }
        });
    }).detach();
}

pub(super) fn close_install_review(cx: &mut App) -> bool {
    if cx.global::<DownloadPageState>().plugin_catalog.review.is_none() { return false; }
    cx.update_global(|state: &mut DownloadPageState, _| state.plugin_catalog.review = None);
    true
}

fn capability_name(capability: &crate::plugins::manifest::PluginCapability) -> SharedString {
    use crate::plugins::manifest::PluginCapability::*;
    match capability {
        UiPage => t!("PluginSettings.capability.ui_page"),
        UiWindow => t!("PluginSettings.capability.ui_window"),
        UiHook => t!("PluginSettings.capability.ui_hook"),
        EventGlobal => t!("PluginSettings.capability.event_global"),
        Toast => t!("PluginSettings.capability.toast"),
        NetworkHttp => t!("PluginSettings.capability.network_http"),
        ClipboardRead => t!("PluginSettings.capability.clipboard_read"),
        ClipboardWrite => t!("PluginSettings.capability.clipboard_write"),
        ExternalOpen => t!("PluginSettings.capability.external_open"),
        ResourceRead => t!("PluginSettings.capability.resource_read"),
        StorageKv => t!("PluginSettings.capability.storage_kv"),
        TaskProgress => t!("PluginSettings.capability.task_progress"),
        ConfigRead => t!("PluginSettings.capability.config_read"),
        ConfigWrite => t!("PluginSettings.capability.config_write"),
        DownloadStart => t!("PluginSettings.capability.download_start"),
        GameModCall => t!("PluginSettings.capability.game_mod_call"),
    }
}

fn review_permission_rows(colors: &ThemeColors, manifest: Option<&crate::plugins::manifest::PluginManifest>) -> Div {
    use crate::ui::components::{skeleton, tooltip::Tooltip};

    let explanation = if manifest.is_some() {
        t!("PluginSettings.review_note")
    } else {
        t!("PluginSettings.review_loading")
    };
    let value = |id: &'static str, text: Option<String>| -> AnyElement {
        match text {
            None => skeleton::skeleton_text(
                SharedString::from(format!("plugin-review-placeholder-{id}")),
                div().h(px(20.)).w_full().flex().items_center().child(
                    skeleton::static_block(px(0.), px(9.), px(4.), colors.text_secondary, 0.10)
                        .w(relative(0.63)).max_w(px(196.)),
                ),
            ),
            Some(text) if text.is_empty() => {
                plugin_install::notice(colors, t!("PluginSettings.project_none")).into_any_element()
            }
            Some(text) => {
                let label = plugin_install::notice(colors, text.into()).text_color(colors.text_primary);
                if id == "capabilities" && let Some(manifest) = manifest {
                    let ids = manifest.capabilities.iter().map(|cap| cap.as_str()).collect::<Vec<_>>().join(" · ");
                    return Tooltip::new(ids).attach(label.id("plugin-review-capabilities")).into_any_element();
                }
                label.into_any_element()
            }
        }
    };
    let capabilities = manifest.map(|m| m.capabilities.iter()
        .map(|cap| capability_name(cap).to_string()).collect::<Vec<_>>().join(" · "));
    let mut rows = plugin_install::permissions(colors, t!("PluginSettings.review_required"), explanation)
        .child(plugin_install::permission_row(colors, lucide_gpui::icon!(shield_check),
            t!("PluginSettings.review_capabilities"), value("capabilities", capabilities)))
        .child(plugin_install::permission_row(colors, lucide_gpui::icon!(network),
            t!("PluginSettings.project_network"), value("network", manifest.map(|m| m.permissions.network_allow.join("\n")))))
        .child(plugin_install::permission_row(colors, lucide_gpui::icon!(folder_open),
            t!("PluginSettings.project_resources"), value("resource", manifest.map(|m| m.permissions.resource_allow.join("\n")))))
        .child(plugin_install::permission_row(colors, lucide_gpui::icon!(external_link),
            t!("PluginSettings.project_external"), value("external", manifest.map(|m| m.permissions.external_allow.join("\n")))));
    if let Some(manifest) = manifest && !manifest.dependencies.is_empty() {
        let requirements = manifest.dependencies.iter().map(|(id, constraint)| format!("{id}  {constraint}"))
            .collect::<Vec<_>>().join("\n");
        rows = rows.child(plugin_install::permission_row(colors, lucide_gpui::icon!(blocks),
            t!("PluginSettings.review_dependencies"), value("dependencies", Some(requirements))));
    }
    rows
}

// Keep the shell, close button and confirmation controls stationary while a
// verified manifest replaces its skeleton. Opening/closing belongs to Modal.
#[derive(IntoElement)]
struct ReviewBody {
    phase: usize,
    panel: Div,
}

impl RenderOnce for ReviewBody {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let enter = crate::ui::animation::section_entrance(
            window, "plugin-install-review-phase", self.phase,
            crate::ui::animation::SectionMotion {
                travel: 0., from_opacity: 0.78, duration: std::time::Duration::from_millis(145),
            },
        );
        enter(self.panel.into_any_element())
    }
}

pub(super) fn render_install_review(colors: &ThemeColors, viewport: Size<Pixels>, cx: &App) -> Option<AnyElement> {
    use crate::ui::components::modal;
    let state = cx.global::<DownloadPageState>();
    state.plugin_install_review_revision()?;
    let review = state.plugin_catalog.review.as_ref()?;
    let plugin = &review.plugin;
    let installed = runtime::plugin_manifest_snapshot(cx, &plugin.id);
    let updating = installed.is_some();
    let action = if updating { t!("DownloadPage.plugins_update") } else { t!("DownloadPage.plugins_install") };
    let title = if updating { t!("PluginSettings.review_update") } else { t!("PluginSettings.review_install") };
    let handle = modal::DismissHandle::new();
    let close = handle.clone();
    let cancel = handle.clone();
    let actions = colors.system_actions();
    let image_cache = state.mod_image_cache.as_ref().and_then(|cache| cache.upgrade());
    let image = plugin.icon.as_ref().and_then(|icon| icon.url(&plugin.id)).map(|url| {
        let image = img(url);
        match &image_cache { Some(cache) => image.image_cache(cache), None => image }
    });
    let header = plugin_install::Header {
        title,
        icon: plugin_icon::render(colors, px(42.), image),
        name: plugin.name.clone().into(),
        metadata: plugin_metadata(plugin, installed.as_ref().map(|m| m.version.as_str())).into(),
    };
    let (panel, confirmed) = match review.result.as_ref() {
        None => {
            // No hover, focus or action before verification. This is not a
            // disabled-looking live button and cannot commit an install.
            let pending = div().id("plugin-review-pending")
                .flex_none().flex().items_center().justify_center()
                .rounded(px(10.)).h(px(34.)).min_w(px(76.)).px(px(12.))
                .bg(actions.surface).text_color(actions.text_secondary)
                .text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(action);
            (review_permission_rows(colors, None), pending)
        }
        Some(Err(error)) => {
            let panel = plugin_install::failure(colors, t!("PluginSettings.review_unavailable"),
                crate::utils::log_privacy::redact_log_text(error).into_owned());
            let plugin = plugin.clone();
            let retry = primary_button(&actions, "plugin-review-retry", t!("common.retry"))
                .h(px(34.)).min_w(px(76.))
                .on_click(move |event, _, cx| {
                    if event.standard_click() { review_install(cx, plugin.clone()); }
                });
            (panel, retry)
        }
        Some(Ok(package)) => {
            let install = primary_button(&actions, "plugin-review-install", action)
                .h(px(34.)).min_w(px(76.))
                .on_click(|event, _, cx| {
                    if event.standard_click() { install_reviewed(cx); }
                });
            (review_permission_rows(colors, Some(&package.manifest)), install)
        }
    };
    let cancel_button = secondary_button(&actions, "plugin-review-cancel", t!("common.cancel"))
        .h(px(34.)).min_w(px(76.)).on_click(move |_, _, cx| cancel.dismiss(cx));
    let phase = match &review.result { None => 0, Some(Ok(_)) => 1, Some(Err(_)) => 2 };
    let card = plugin_install::shell(colors, viewport, header, ReviewBody { phase, panel }, cancel_button, confirmed,
        move |cx| close.dismiss(cx));
    Some(modal::dismissible_layer(card, colors.backdrop, std::rc::Rc::new(|cx| {
        close_install_review(cx);
    }), modal::DismissOptions::default().with_handle(handle)))
}

fn install_reviewed(cx: &mut App) {
    let reviewed = cx.update_global(|state: &mut DownloadPageState, _| {
        if state.tab != DownloadTab::Plugin { return None; }
        let review = state.plugin_catalog.review.as_ref()?;
        let package = review.result.as_ref()?.as_ref().ok()?.clone();
        let id = review.plugin.id.clone();
        if !state.plugin_catalog.installing.insert(id.clone()) { return None; }
        state.plugin_catalog.review = None;
        Some((id, package))
    });
    let Some((id, package)) = reviewed else { return; };
    let start = runtime::start_reviewed_plugin_import(cx, package.path, package.sha256)
        .map_err(|error| error.to_string());
    cx.spawn(async move |cx| {
        let result = async {
            let task = start?;
            crate::tasks::runtime::spawn_io(async move { completed(&task).await })?
                .await.map_err(|error| error.to_string())??;
            Ok::<_, String>(())
        }.await;
        let _ = cx.update(|cx| {
            cx.update_global(|state: &mut DownloadPageState, _| { state.plugin_catalog.installing.remove(&id); });
            match result {
                Ok(()) => toast::success(cx, t!("DownloadPage.plugins_install_success")),
                Err(error) => toast::error(cx, error.into()),
            }
        });
    }).detach();
}

async fn completed(task: &str) -> Result<String, String> {
    let snapshot = wait_for_task(task).await?;
    let message = snapshot.message.as_deref().unwrap_or_default().to_owned();
    if snapshot.status.as_ref() == "completed" {
        Ok(message)
    } else {
        Err(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn grid_reflow_preserves_the_first_result_through_resizes() {
        let mut catalog = State::default();
        let grid = ResourceViewMode::Grid;
        let capacity = super::catalog::grid_capacity(px(1069.), px(433.));
        assert_eq!(capacity, 9);
        // The fourth list page starts at item 21 (zero-based).
        let page = catalog.reflow(3, grid, capacity);
        assert_eq!(page, 2);
        let page = catalog.reflow(page, grid, 12);
        assert_eq!(page, 1);
        assert_eq!(catalog.reflow(page, ResourceViewMode::List, LIST_PAGE_SIZE), 3);
        // A filter reset must never resurrect a stale page.
        assert_eq!(catalog.reflow(0, grid, 6), 0);
    }

    #[::core::prelude::v1::test]
    fn project_readme_only_elides_an_exact_plain_title() {
        assert!(matches!(project_document("Tool", "# Tool"), Readme::Empty));
        let Readme::Ready(doc) = project_document("Tool", "# Tool\n\nUsage.") else { panic!() };
        assert_eq!(doc.blocks.len(), 1);
        for text in ["# Tool for Windows", "# [Tool](https://example.org)", "## Tool", "# **Tool**"] {
            assert!(matches!(project_document("Tool", text), Readme::Ready(_)), "{text}");
        }
    }

    struct DetailsProbe;

    impl Render for DetailsProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().children(render_project(
                &crate::ui::theme::ThemeColors::new(0., None),
                window,
                cx,
            ))
        }
    }

    struct CatalogProbe(Entity<BoundedImageCache>);

    impl Render for CatalogProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            render_panel(&crate::ui::theme::ThemeColors::new(0., None), window, cx, &self.0)
        }
    }

    fn sample_plugin(id: &str) -> registry::Plugin {
        registry::Plugin {
            id: id.into(),
            name: "Test Tools".into(),
            description: "Plugin description with enough text to exceed a narrow card. ".repeat(6),
            publisher: "BMCBL".into(),
            status: "official".into(),
            category: Some("tools".into()),
            version: "1.0.0".into(),
            package_download_count: Some(42),
            github_star_count: Some(15),
            tags: vec!["tools".into(), "networking".into(), "p2p".into()],
            icon: None,
        }
    }

    #[gpui::test]
    fn plugin_catalog_rows_fill_the_list_and_open_details(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(runtime::PluginRegistry::default());
            let mut state = DownloadPageState::default();
            state.tab = DownloadTab::Plugin;
            let mut catalog = registry::Catalog::default();
            catalog.plugins = vec![sample_plugin("first")].into();
            state.plugin_catalog.catalog = Some(catalog);
            cx.set_global(state);
        });
        let (_, visual) = cx.add_window_view(|_, cx| {
            CatalogProbe(BoundedImageCache::new(
                BoundedImageCacheConfig::default(),
                cx,
            ))
        });
        visual.simulate_resize(size(px(972.), px(600.)));
        let wide = visual.debug_bounds("catalog-row-first").unwrap();
        let downloads = visual.debug_bounds("plugin-downloads-first").unwrap();
        let stars = visual.debug_bounds("plugin-stars-first").unwrap();
        let action = visual.debug_bounds("plugin-action-first").unwrap();
        assert!(
            downloads.right() <= stars.left(),
            "{downloads:?} overlaps {stars:?}"
        );
        assert!(
            stars.right() <= action.left(),
            "{stars:?} overlaps {action:?}"
        );
        assert!(wide.right() >= px(950.), "{wide:?}");
        assert!(wide.size.height < px(90.), "{wide:?}");

        visual.update(|_, cx| {
            cx.update_global(|state: &mut DownloadPageState, _| {
                state.plugin_catalog.catalog.as_mut().unwrap().plugins =
                    vec![sample_plugin("first"), sample_plugin("second")].into();
            });
        });
        visual.simulate_resize(size(px(640.), px(460.)));
        let first = visual.debug_bounds("catalog-row-first").unwrap();
        let second = visual.debug_bounds("catalog-row-second").unwrap();
        // The compact catalog prioritizes the name and action; full metrics
        // remain available in the project overview.
        assert!(visual.debug_bounds("plugin-downloads-first").is_none());
        assert!(visual.debug_bounds("plugin-stars-first").is_none());
        let action = visual.debug_bounds("plugin-action-first").unwrap();
        assert!(action.right() <= first.right(), "{action:?} outside {first:?}");
        assert!(first.right() >= px(618.), "{first:?}");
        assert_eq!(first.size.height, wide.size.height);
        assert_eq!(first.left(), second.left());
        assert_eq!(first.right(), second.right());
        assert_eq!(first.bottom(), second.top());
        visual.simulate_click(first.center(), Modifiers::default());
        visual.update(|_, cx| {
            let state = cx.global::<DownloadPageState>();
            let details = state.plugin_catalog.details.as_ref().unwrap();
            assert_eq!(details.plugin.id, "first");
            assert_eq!(details.plugin.package_download_count, Some(42));
            assert_eq!(details.plugin.github_star_count, Some(15));
        });
    }

    #[gpui::test]
    fn plugin_project_keeps_the_search_and_list_page(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(runtime::PluginRegistry::default());
            let mut state = DownloadPageState::default();
            state.tab = DownloadTab::Plugin;
            state.search_query = "test-tools".into();
            state.set_page_index(2);
            state.plugin_catalog.details = Some(Details {
                section: ProjectSection::default(),
                plugin: sample_plugin("test-tools"),
                readme: Readme::Ready(parse_document(&"README paragraph.\n\n".repeat(80))),
                package: None,
                load: None,
            });
            cx.set_global(state);
        });
        let (_, visual) = cx.add_window_view(|_, _| DetailsProbe);
        visual.simulate_resize(size(px(760.), px(460.)));
        let bounds = visual.debug_bounds("plugin-project").unwrap();
        assert_eq!(bounds.size.width, px(760.));
        assert_eq!(bounds.size.height, px(460.));
        // Even a project with a long description has room for its README.
        let body = visual.debug_bounds("plugin-project-body").unwrap();
        assert!(body.top() - bounds.top() <= px(190.), "{body:?}");
        let close = visual.debug_bounds("plugin-project-back").unwrap();
        assert!(close.origin.y + close.size.height <= bounds.origin.y + bounds.size.height);
        visual.simulate_click(close.center(), Modifiers::default());
        visual.update(|window, cx| {
            assert!(
                render_project(&crate::ui::theme::ThemeColors::new(0., None), window, cx).is_none()
            );
            let state = cx.global::<DownloadPageState>();
            assert_eq!(state.tab, DownloadTab::Plugin);
            assert_eq!(state.search_query.as_ref(), "test-tools");
            assert_eq!(state.page_index, 2);
        });
    }
}
