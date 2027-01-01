use crate::core::minecraft::package_architecture::PackageArchitecture;
use crate::core::version::settings::LoaderMode;
use super::catalog::tag;
use super::state::DownloadRemoteVersion;
use crate::core::minecraft::game_package::{self, GDK_CDN_BASES};
use crate::tasks::task_manager;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::input::{Input, InputState};
use crate::ui::components::toast;
use crate::ui::components::{button::{self, command}, dialog};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{
    DownloadChannelFilter, DownloadLoaderFilter, DownloadPageState, GameDialogCdnResult,
    GameDialogKind, GameDialogState, ImportAfterInstall,
};
use crate::ui::views::download::{
    DownloadTab, GamePanelObserveSignature, build_game_panel_observe_signature,
};
use crate::ui::views::tasks::task_stage_text;
use crate::utils::file_ops;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::sync::Arc;
use tracing::warn;

use super::common::status_card;

const GAME_ROW_PITCH_PX: f32 = 76.;
const REFERENCE_MIN_PAGE_SIZE: usize = 6;

fn game_page_size(height: Pixels) -> usize {
    // A compact window can scroll the remainder of the reference six-row page.
    // Taller windows still show more real entries without extra pagination.
    ((height / px(GAME_ROW_PITCH_PX)).floor() as usize).clamp(REFERENCE_MIN_PAGE_SIZE, 120)
}

fn page_at_item(item: usize, size: usize) -> usize {
    item / size.max(1)
}

#[cfg(test)]
mod viewport_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn resize_counts_full_rows_and_keeps_the_previous_first_result_on_page() {
        assert_eq!(game_page_size(px(7. * GAME_ROW_PITCH_PX + 3.)), 7);
        assert_eq!(game_page_size(px(16. * GAME_ROW_PITCH_PX + 6.)), 16);
        assert_eq!(game_page_size(px(21.)), 6);
        assert_eq!(game_page_size(px(300.)), 6);
        let anchor = 5 * 7;
        let page = page_at_item(anchor, 16);
        assert!((page * 16..(page + 1) * 16).contains(&anchor));
        assert_eq!(page_at_item(anchor, 7), 5);
    }
}

fn page_viewport_probe() -> impl IntoElement {
    canvas(
        |bounds, _, cx| {
            let next = game_page_size(bounds.size.height);
            let state = cx.global::<DownloadPageState>();
            if bounds.size.height > px(0.) && next != state.page_size {
                cx.defer(move |cx| {
                    let state = cx.global::<DownloadPageState>();
                    if state.tab != DownloadTab::Game || state.page_size == next {
                        return;
                    }
                    cx.update_global(|state: &mut DownloadPageState, _| {
                        let first = state.page_index.saturating_mul(state.page_size.max(1));
                        let anchor = *state.game_page_anchor.get_or_insert(first);
                        state.page_index = page_at_item(anchor, next);
                        state.page_size = next;
                        state.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                    });
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod filter_tests {
    use super::*;
    use std::cell::Cell;

    #[::core::prelude::v1::test]
    fn compatibility_queries_are_limited_to_requested_matching_versions() {
        let mut state = DownloadPageState::default();
        state.channel_filter = DownloadChannelFilter::All;
        state.versions = (0..632)
            .map(|index| DownloadRemoteVersion {
                architecture: PackageArchitecture::X64,
                date: None,
                package_version: Some(format!("pkg-{index:04}").into()),
                package_id: format!("package-{index}").into(),
                version: format!("26.{index}").into(),
                version_type: if index < 40 { 0 } else { index % 3 },
                build_type: "GDK".into(),
                archival_status: None,
                meta_present: true,
                md5: None,
                is_gdk: index < 40 || index % 3 != 0,
            })
            .collect();

        // The previous implementation called compatibility support for every
        // GDK release, regardless of the selected filter or search.
        let eager_calls = state.versions.iter()
            .filter(|version| version.is_gdk && version.version_type == 0)
            .count();
        assert_eq!(eager_calls, 40);
        let queries = Cell::new(0);
        let matching_ids = |state: &DownloadPageState| {
            queries.set(0);
            let matches = version_filter(state, |version| {
                queries.set(queries.get() + 1);
                version.ends_with('0')
            });
            state.versions.iter()
                .filter(|row| matches(row))
                .map(|row| row.package_id.clone())
                .collect::<Vec<_>>()
        };
        for filter in [DownloadLoaderFilter::All, DownloadLoaderFilter::Vanilla] {
            state.loader_filter = filter;
            state.search_query = "".into();
            assert_eq!(
                matching_ids(&state),
                state.versions.iter().map(|row| row.package_id.clone()).collect::<Vec<_>>()
            );
            assert_eq!(queries.get(), 0);
            state.search_query = " PKG-0010 ".into();
            assert_eq!(matching_ids(&state), [SharedString::from("package-10")]);
            assert_eq!(queries.get(), 0);
        }

        state.loader_filter = DownloadLoaderFilter::LeviLamina;
        state.search_query = "".into();
        assert_eq!(
            matching_ids(&state),
            [0, 10, 20, 30].map(|index| SharedString::from(format!("package-{index}")))
        );
        assert_eq!(queries.get(), eager_calls);

        state.search_query = " PKG-0010 ".into();
        assert_eq!(matching_ids(&state), [SharedString::from("package-10")]);
        assert_eq!(queries.get(), 1);

        state.channel_filter = DownloadChannelFilter::Beta;
        assert!(matching_ids(&state).is_empty());
        assert_eq!(queries.get(), 0);

        // The ordinary cache rebuild also keeps the actual compatibility result.
        state.channel_filter = DownloadChannelFilter::Release;
        state.levilamina_support.versions.insert("1.26.10.0".to_owned(), vec!["1.0.0".to_owned()]);
        let cache = rebuild_game_panel_render_cache(&state, build_game_panel_render_signature(&state));
        assert_eq!(cache.filtered_total, 1);
        assert_eq!(cache.page_rows[0].package_id, SharedString::from("package-10"));
    }
}

type GamePanelRenderSignature = (
    u64,
    usize,
    SharedString,
    DownloadChannelFilter,
    DownloadLoaderFilter,
    bool,
    usize,
    usize,
    usize,
);

pub(crate) struct DownloadGamePanelView {
    _subscriptions: Vec<Subscription>,
    icon_cache: Entity<BoundedImageCache>,
    render_cache: GamePanelRenderCache,
    active: bool,
    last_observed_signature: GamePanelObserveSignature,
}

impl DownloadGamePanelView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let last_observed_signature = cx.read_global(|state: &DownloadPageState, _cx| {
            build_game_panel_observe_signature(state)
        });
        let mut subscriptions = vec![cx.observe_global::<DownloadPageState>(|this, cx| {
            let state = cx.global::<DownloadPageState>();
            if !this.active || state.tab != DownloadTab::Game {
                return;
            }
            let signature = build_game_panel_observe_signature(state);
            if this.last_observed_signature != signature {
                this.last_observed_signature = signature;
                cx.notify();
            }
        })];
        subscriptions.push(
            cx.observe_global::<crate::ui::state::theme::ThemeState>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
        );
        subscriptions.push(cx.observe_global::<crate::ui::state::local_versions::LocalVersionsState>(|this, cx| {
            if this.active { cx.notify(); }
        }));
        subscriptions.push(cx.observe_global::<I18n>(|this, cx| {
            if this.active {
                cx.notify();
            }
        }));
        subscriptions.shrink_to_fit();
        let icon_cache = BoundedImageCache::new(
            BoundedImageCacheConfig {
                max_items: 4,
                max_bytes: 4 * 1024 * 1024,
            },
            cx,
        );

        Self {
            _subscriptions: subscriptions,
            icon_cache,
            render_cache: GamePanelRenderCache::default(),
            active: false,
            last_observed_signature,
        }
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.last_observed_signature = build_game_panel_observe_signature(cx.global());
            cx.notify();
        }
    }
}

impl Render for DownloadGamePanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme = cx.global::<crate::ui::state::theme::ThemeState>();
        let colors = theme.colors(now);

        render_game_panel(
            window,
            cx,
            &colors,
            &self.icon_cache,
            &mut self.render_cache,
        )
    }
}

#[derive(Default)]
pub(super) struct GamePanelRenderCache {
    last_signature: Option<GamePanelRenderSignature>,
    filtered_total: usize,
    page_rows: Arc<[DownloadRemoteVersion]>,
    latest_release: Option<SharedString>,
    latest_preview: Option<SharedString>,
    rows: super::catalog::Rows<VersionRow>,
}

fn build_game_panel_render_signature(state: &DownloadPageState) -> GamePanelRenderSignature {
    (
        state.versions_revision,
        state.versions.len(),
        state.search_query.clone(),
        state.channel_filter,
        state.loader_filter,
        state.sort_by_date,
        state.page_index,
        state.page_size,
        state.levilamina_support.versions.len(),
    )
}

fn version_filter<'a>(
    state: &'a DownloadPageState,
    supports_game: impl Fn(&str) -> bool + 'a,
) -> impl Fn(&DownloadRemoteVersion) -> bool + 'a {
    let query = state.search_query.to_lowercase();
    let trimmed_query = query.trim().to_owned();
    move |version: &DownloadRemoteVersion| {
        let channel_matches = match state.channel_filter {
            DownloadChannelFilter::All => true,
            DownloadChannelFilter::Release => version.version_type == 0,
            DownloadChannelFilter::Beta => version.version_type == 1,
            DownloadChannelFilter::Preview => version.version_type >= 2,
        };
        let requires_loader = state.loader_filter == DownloadLoaderFilter::LeviLamina;
        if !channel_matches || (requires_loader && (!version.is_gdk || version.architecture != PackageArchitecture::X64 || version.version_type != 0)) {
            return false;
        }
        if !trimmed_query.is_empty()
            && !(version.version.to_lowercase().contains(&trimmed_query)
                || version
                    .package_version
                    .as_ref()
                    .is_some_and(|v| v.contains(&trimmed_query))
                || version.build_type.to_lowercase().contains(&trimmed_query))
        {
            return false;
        }
        // Compatibility is optional: a Release that supports a loader
        // can still be installed without it. Avoid scanning compatibility
        // data unless the user has explicitly requested that filter.
        !requires_loader || supports_game(&version.version)
    }
}

pub(super) fn matching_version_count(state: &DownloadPageState) -> usize {
    let matches_filter = version_filter(state, |version| state.levilamina_support.supports_game(version));
    state
        .versions
        .iter()
        .filter(|version| matches_filter(version))
        .count()
}

fn release_key(value: &str) -> Option<[u64; 4]> {
    let mut key = [0; 4];
    let mut count = 0;
    for (index, piece) in value.trim().split('.').enumerate() {
        *key.get_mut(index)? = piece.parse().ok()?;
        count += 1;
    }
    (count >= 2).then_some(key)
}

fn latest_version_package(versions: &[DownloadRemoteVersion], preview: bool) -> Option<SharedString> {
    versions.iter()
        .filter(|version| (if preview { version.version_type >= 2 } else { version.version_type == 0 }) && version.meta_present
            && !matches!(version.archival_status, Some(0 | 1)))
        .filter_map(|version| {
            let key = release_key(version.version.as_ref())?;
            Some((key, &version.date, version.is_gdk, &version.package_id))
        })
        .max().map(|(_, _, _, id)| id.clone())
}

fn retry_versions(cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        if !state.loading {
            state.force_refresh_next = true;
            state.error = None;
        }
    });
}

fn retry_action(c: &ThemeColors) -> Stateful<Div> {
    crate::ui::components::button::secondary_button(c, "game-versions-retry", t!("common.retry"))
        .h(px(31.)).on_click(|_, _, cx| retry_versions(cx))
}

fn rebuild_game_panel_render_cache(
    state: &DownloadPageState,
    signature: GamePanelRenderSignature,
) -> GamePanelRenderCache {
    let matches_filter = version_filter(state, |version| state.levilamina_support.supports_game(version));
    let mut versions = state
        .versions
        .iter()
        .filter(|v| matches_filter(v))
        .collect::<Vec<_>>();
    if state.sort_by_date {
        versions.sort_by(|a, b| b.date.cmp(&a.date));
    }
    let filtered_total = versions.len();
    let size = state.page_size.max(1);
    let page = state
        .page_index
        .min(filtered_total.div_ceil(size).saturating_sub(1));
    let page_rows = versions
        .into_iter()
        .skip(page * size)
        .take(size)
        .cloned()
        .collect();
    GamePanelRenderCache {
        last_signature: Some(signature),
        filtered_total,
        page_rows,
        latest_release: latest_version_package(&state.versions, false),
        latest_preview: latest_version_package(&state.versions, true),
        rows: Default::default(),
    }
}

fn game_row_shell(c: &ThemeColors) -> Div {
    h_stack().w_full().h(px(GAME_ROW_PITCH_PX)).px(px(10.)).gap(px(14.))
        .items_center().border_b_1().border_color(c.border)
}

fn render_loading_placeholder(c: &ThemeColors, state: &DownloadPageState) -> Div {
    use crate::ui::components::skeleton::{skeleton_text, static_block, text_lines};
    let c = *c;
    let rows = uniform_list_each(
        "download-game-loading",
        state.page_size,
        move |row, _, _| game_row_shell(&c)
            .child(static_block(px(38.), px(38.), px(7.), c.text_secondary, 0.10).flex_none())
            .child(div().flex_1().min_w(px(0.)).child(skeleton_text(
                format!("game-versions-loading-{row}").into(),
                text_lines(&c, &[(96., 11.), (151., 9.)], px(6.)),
            )))
            .child(static_block(px(50.), px(31.), px(16.), c.text_secondary, 0.10).flex_none()),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(GAME_ROW_PITCH_PX))
    .flex_1().min_h(px(0.)).min_w(px(0.))
    .scrollbar_width(px(0.));
    game_rows_viewport(rows.into_any_element())
}

fn game_rows_viewport(body: AnyElement) -> Div {
    div().relative().flex_1().min_h(px(0.)).w_full()
        .child(div().size_full().flex().child(body))
        .child(page_viewport_probe())
}

pub(super) fn render_game_panel(
    window: &mut Window,
    cx: &mut App,
    colors: &ThemeColors,
    icon_cache: &Entity<BoundedImageCache>,
    cache: &mut GamePanelRenderCache,
) -> Div {
    let i18n = cx.global::<I18n>().clone();
    let render_signature =
        cx.read_global(|state: &DownloadPageState, _cx| build_game_panel_render_signature(state));
    if cache.last_signature.as_ref() != Some(&render_signature) {
        let mut next = cx.read_global(|state: &DownloadPageState, _cx| {
            rebuild_game_panel_render_cache(state, render_signature.clone())
        });
        next.rows = std::mem::take(&mut cache.rows);
        *cache = next;
    }

    let state = cx.global::<DownloadPageState>();
    let panel = div()
        .size_full()
        .flex()
        .flex_col()
        .min_h(px(0.))
        .min_w(px(0.));

    if state.versions.is_empty()
        && ((state.loading || state.force_refresh_next) || (!state.loaded && state.error.is_none()))
    {
        return panel.child(render_loading_placeholder(colors, state));
    }

    if let Some(err) = state.error.clone().filter(|_| state.versions.is_empty()) {
        return panel.child(v_stack().items_start().gap(px(10.)).p(px(18.))
            .child(status_card(colors, &t!("DownloadPage.load_error", error = &err.to_string()),
                Some(colors.danger)))
            .child(retry_action(colors)));
    }

    if state.versions.is_empty() {
        return panel.child(div().p(px(18.)).child(status_card(
            colors,
            t!("DownloadPage.no_data").as_ref(),
            None,
        )));
    }

    let filtered_total = cache.filtered_total;
    let page_rows = Arc::clone(&cache.page_rows);
    let row_count = page_rows.len();
    let latest_release = cache.latest_release.clone();
    let latest_preview = cache.latest_preview.clone();
    let handle = UniformListScrollHandle::with_base_handle(state.game_rows_scroll.clone());
    let refresh_error = state.error.clone();

    // Page size is bounded to 120. Materialize retained entities for this
    // page, while GPUI still lays out/paints only viewport rows.
    let local_versions = crate::ui::hooks::local_versions::snapshot(cx);
    let props = page_rows.iter().enumerate().map(|(index, row)| {
        let local_path = state.local_path_by_package.get(&row.package_id).cloned().or_else(|| {
            let file_name = catalog_file_name(&row.version, row.is_gdk, row.architecture);
            state.local_files.contains(&file_name).then(|| local_game_file_path(&file_name))
        });
        let operation = state.operations_by_package.get(&row.package_id);
        VersionRow {
            version: row.clone(), local_path, colors: *colors, icons: icon_cache.clone(), language: i18n.revision(),
            pending: operation.map(|op| state.task_snapshots.get(op.task_id.as_ref())
                .map(|snapshot| task_stage_text(&snapshot.stage)).unwrap_or_else(|| t!("common.processing"))),
            latest: (if row.version_type >= 2 { latest_preview.as_ref() } else { latest_release.as_ref() }) == Some(&row.package_id),
            installed: local_versions.versions.iter().any(|installed| version_is_installed(row, installed)),
            capability: row.is_gdk && row.architecture == PackageArchitecture::X64 && row.version_type == 0 && state.levilamina_support_loaded
                && state.levilamina_support.supports_game(&row.version),
            first_row: index == 0,
        }
    }).collect();
    let views = cache.rows.update(props, |row| row.version.catalog_key(), version_row, cx);
    let rows = uniform_list_each("download-game-rows-scroll", row_count,
        move |index, _, _| views[index].clone(),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(GAME_ROW_PITCH_PX))
    .track_scroll(handle)
    .flex_1()
    .min_h(px(0.))
    .min_w(px(0.))
    .scrollbar_width(px(0.));

    let body = if row_count == 0 {
        center()
            .flex_1()
            .text_color(colors.text_secondary)
            .child(t!("DownloadPage.no_data"))
            .into_any_element()
    } else {
        rows.into_any_element()
    };
    let state = cx.global::<DownloadPageState>();
    panel
        .child(game_rows_viewport(super::catalog::present_page_turn(
            body, state, window, state.page_index,
        ).into_any_element()))
        .when_some(refresh_error, |s, error| {
            s.child(h_stack().items_center().gap(px(8.)).pr(px(10.))
                .child(div().flex_1().min_w(px(0.)).child(super::loading::refresh_error(
                    colors, t!("DownloadPage.load_error", error = &error),
                )))
                .child(retry_action(colors)))
        })
        .child(render_pager(cx, colors, filtered_total, window.viewport_size().width))
}

pub(super) fn go_to(page: usize, cx: &mut App) {
    cx.update_global(|s: &mut DownloadPageState, _| {
        let previous = s.page_index;
        super::catalog::commit_page_turn(s, DownloadTab::Game, previous, page);
        s.set_page_index(page);
        s.game_rows_scroll.set_offset(point(px(0.), px(0.)));
    });
}

fn render_pager(cx: &mut App, c: &ThemeColors, total: usize, width: Pixels) -> Div {
    let state = cx.global::<DownloadPageState>();
    let page = super::catalog::Page::known(state.page_index, state.page_size, total);
    page.footer(c, go_to, cx, width)
}

fn catalog_file_name(version: &str, is_gdk: bool, architecture: PackageArchitecture) -> SharedString {
    let stem = crate::core::minecraft::package_architecture::catalog_stem(version, architecture);
    sanitize_game_file_name(&stem, &stem, is_gdk)
}

fn architecture_caption(architecture: PackageArchitecture) -> SharedString {
    #[cfg(windows)]
    {
        use crate::core::minecraft::package_architecture::{compatibility, Compatibility};
        let mode = match compatibility(architecture) {
            Compatibility::Native => t!("LaunchPrereq.architecture.native"),
            Compatibility::Emulated => t!("LaunchPrereq.architecture.emulated"),
            Compatibility::Unsupported => t!("LaunchPrereq.architecture.unsupported"),
            Compatibility::Unknown => t!("LaunchPrereq.architecture.unknown"),
        };
        format!("{} · {mode}", architecture.label()).into()
    }
    #[cfg(not(windows))]
    {
        architecture.label().into()
    }
}

fn package_label(v: &DownloadRemoteVersion) -> SharedString {
    v.package_version
        .clone()
        .unwrap_or_else(|| v.version.clone())
}

fn version_is_installed(
    remote: &DownloadRemoteVersion,
    local: &crate::core::version::launch_versions::LaunchVersionEntry,
) -> bool {
    let platform = if remote.is_gdk { "gdk" } else { "uwp" };
    let release = crate::ui::hooks::local_versions::edition(local)
        == crate::core::minecraft::paths::Edition::Release;
    #[cfg(windows)]
    if remote.architecture == PackageArchitecture::Unknown || remote.architecture != local.architecture { return false; }
    local.kind.eq_ignore_ascii_case(platform)
        && release == (remote.version_type == 0)
        && (local.version.as_ref() == remote.version.as_ref()
            || remote.package_version.as_ref().is_some_and(|number| !number.is_empty() && local.manifest_version.as_ref() == number.as_ref()))
}

fn game_icon(version_type: i32) -> &'static str {
    if version_type == 0 { "images/minecraft/Release.png" } else { "images/minecraft/Preview.png" }
}

// The row and the install shortcut describe exactly the same package.
fn row_dialog(v: &DownloadRemoteVersion, path: Option<SharedString>) -> GameDialogState {
    GameDialogState {
        icon: None,
        choosing_icon: false,
        kind: if path.is_some() { GameDialogKind::LocalActions } else { GameDialogKind::ConfirmDownload },
        version: v.version.clone(),
        package_id: v.package_id.clone(),
        version_type: v.version_type,
        md5: v.md5.clone(),
        is_gdk: v.is_gdk,
        architecture: v.architecture,
        cache_policy: Default::default(),
        import_after: None,
        file_name: catalog_file_name(&v.version, v.is_gdk, v.architecture),
        local_path: path,
    }
}

#[derive(PartialEq)]
struct VersionRow {
    version: DownloadRemoteVersion,
    local_path: Option<SharedString>,
    colors: ThemeColors,
    icons: Entity<BoundedImageCache>,
    language: u64,
    pending: Option<SharedString>,
    latest: bool,
    installed: bool,
    capability: bool,
    first_row: bool,
}

fn version_row(row: &VersionRow, _: &mut Window, cx: &mut App) -> AnyElement {
    render_version_row(row, cx.global::<I18n>()).into_any_element()
}

fn render_version_row(row: &VersionRow, i18n: &I18n) -> Stateful<Div> {
    let (c, v, icons) = (&row.colors, &row.version, &row.icons);
    let (latest, installed, first_row, capability) = (row.latest, row.installed, row.first_row, row.capability);
    let local_path = row.local_path.clone();
    let local = local_path.is_some();
    let detail_local_path = local_path.clone();
    let unavailable = !local && (!v.meta_present || matches!(v.archival_status, Some(0 | 1)));
    let disabled = unavailable || row.pending.is_some();
    let pending = row.pending.clone();
    let key = render_fingerprint(&v.catalog_key());
    let icon = game_icon(v.version_type);
    let name = h_stack()
        .items_center()
        .gap(px(14.))
        .min_w(px(0.))
        .overflow_hidden()
        .child(
            super::catalog::Thumbnail {
                cache: icons.clone(), source: AssetLocation::Embedded(icon.into()), edge: px(38.),
                radius: px(7.), fit: ObjectFit::Contain,
                placeholder: { let c = *c; move || super::catalog::logo(&c, lucide_gpui::icon!(gamepad_2)).into_any_element() },
            },
        )
        .child(
            v_stack()
                .min_w(px(0.))
                .child(
                    h_stack().min_w(px(0.)).items_center().gap(px(6.))
                        .child(div().min_w(px(0.)).truncate().text_size(px(14.)).line_height(px(18.))
                            .font_weight(FontWeight::SEMIBOLD).text_color(c.text_primary)
                            .when(!disabled, |title| title.group_hover("game-version-row", |title| {
                                title.text_color(c.system_actions().accent_text)
                            }))
                            .child(v.version.clone()))
                        .when(latest, |title| title.child(tag(&c.system_actions(), t!("Catalog.latest_release_badge"), true).text_color(c.system_actions().accent_text))),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(c.text_secondary)
                        .child(format!("{} · {} · {} · {}",
                            channel_label(i18n, v.version_type),
                            if v.is_gdk { "GDK" } else { "UWP" },
                            architecture_caption(v.architecture),
                            package_label(v),
                        )),
                ),
        );
    let action = if disabled {
        let label = pending.unwrap_or_else(|| {
            if unavailable { t!("Catalog.unavailable") } else { t!("common.loading") }
        });
        div().min_w(px(50.)).truncate().text_size(px(12.))
            .text_color(c.text_secondary).child(label).into_any_element()
    } else {
        let v = v.clone();
        let id = ("download-install", key);
        let action = if local {
            command(c, id, false).h(px(31.)).px(px(10.)).rounded_full()
                .child(t!("Catalog.options"))
        } else {
            super::catalog::install(c, id)
        };
        action
            .when(first_row && !local, |button| {
                button.relative().child(crate::ui::onboarding::targets::observe(
                    crate::ui::onboarding::targets::Target::GameInstall,
                ))
            })
            .on_click(move |event, window, cx| {
                if event.standard_click() {
                    open_game_dialog(window, cx, row_dialog(&v, local_path.clone()));
                }
            }).into_any_element()
    };
    let status = if installed {
        Some(t!("PluginSettings.installed"))
    } else if local {
        Some(t!("Catalog.saved"))
    } else if capability {
        Some(t!("DownloadPage.levilamina_supported"))
    } else {
        None
    };
    let v = v.clone();
    let source = detail_local_path;
    let content = h_stack().id(("download-version-row", key)).flex_1().min_w(px(0.))
        .h_full().items_center().gap(px(15.))
        .child(name.flex_1())
        .children(status.map(|label| {
            div().flex_none().text_size(px(13.)).text_color(c.text_secondary).whitespace_nowrap().child(label)
        }))
        .when(!disabled, |body| {
            body.tab_index(0).cursor_pointer()
                .focus_visible(|s| s.underline().text_color(c.accent_text))
                .on_click(move |event, _, cx| {
                    if !event.standard_click() { return; }
                    let dialog = row_dialog(&v, source.clone());
                    cx.update_global(|s: &mut DownloadPageState, _| {
                        s.game_detail = Some(v.clone());
                        s.game_dialog = Some(dialog);
                    });
                })
        });
    game_row_shell(c)
        .id(("download-version-shell", key))
        .group("game-version-row")
        .when(!disabled, |shell| shell.hover(|row| row.bg(c.surface_hover)))
        .child(content)
        .child(action)

}

pub(super) fn details(
    c: &ThemeColors,
    v: &DownloadRemoteVersion,
    dialog: GameDialogState,
    i18n: &I18n,
) -> Div {
    let line = |label: SharedString, value: SharedString| {
        h_stack().items_center().min_h(px(39.)).gap(px(12.))
            .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).text_color(c.text_secondary).child(label))
            .child(div().min_w(px(0.)).truncate().text_size(px(13.))
                .font_weight(FontWeight::MEDIUM).child(value))
    };
    let next = if dialog.local_path.is_some() { t!("DownloadPage.local_package_actions_title") }
        else { t!("Catalog.check") };
    dialog::container(c, px(472.))
        .child(dialog::title_bar(c, t!("Catalog.details"), close_game_dialog))
        .child(v_stack().px(px(24.)).pb(px(12.)).min_w(px(0.))
            .child(version_identity(c, v.version_type, v.version.clone(), channel_label(i18n, v.version_type),
                v.is_gdk, None).pb(px(14.)).border_b_1().border_color(c.border))
            .child(line(t!("Catalog.version"), package_label(v)))
            .child(line(t!("Catalog.updated"), v.date.clone().unwrap_or_else(|| "—".into()))
                .border_t_1().border_color(c.border)))
        .child(dialog::actions(c, div(), command(&c.system_actions(), "game-detail-next", true)
            .h(px(34.)).min_w(px(76.)).child(next)
            .on_click(move |event, w, cx| {
                if event.standard_click() { open_game_dialog(w, cx, dialog.clone()); }
            })))
}

fn version_identity(
    c: &ThemeColors, version_type: i32, version: SharedString, channel: SharedString,
    is_gdk: bool, file_name: Option<String>,
) -> Div {
    h_stack().min_w(px(0.)).items_center().gap(px(12.))
        .child(img(game_icon(version_type)).size(px(38.)).flex_none().rounded(px(8.))
            .object_fit(ObjectFit::Contain))
        .child(v_stack().flex_1().min_w(px(0.)).gap(px(3.))
            .child(div().truncate().font_weight(FontWeight::SEMIBOLD).text_size(px(15.))
                .child(format!("Minecraft {version}")))
            .child(div().truncate().text_size(px(13.)).text_color(c.text_secondary)
                .child(format!("{channel} · {}", if is_gdk { "GDK" } else { "UWP" }))
                .children(file_name.map(|name| format!(" · {name}")))))
}

pub(crate) fn open_content_install(
    remote: crate::core::minecraft::remote_versions::RemoteMinecraftVersion,
    import_after: ImportAfterInstall,
    cx: &mut App,
) -> anyhow::Result<()> {
    let window = crate::app::show_main_window(cx)
        .ok_or_else(|| anyhow::anyhow!("{}", t!("Import.open_failed")))?;
    crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Download);
    cx.update_global(|state: &mut DownloadPageState, _| state.tab = DownloadTab::Game);
    let package_id = SharedString::from(remote.package_id);
    let local_path = cx
        .global::<DownloadPageState>()
        .local_path_by_package
        .get(&package_id)
        .cloned();
    let version = SharedString::from(remote.version);
    let file_name = catalog_file_name(&version, remote.is_gdk, remote.architecture);
    window.update(cx, |_, window, cx| {
        window.activate_window();
        open_game_dialog(
            window,
            cx,
            GameDialogState {
                kind: GameDialogKind::ConfirmDownload,
                icon: None,
                choosing_icon: false,
                version,
                file_name,
                package_id,
                version_type: remote.version_type,
                md5: remote.md5.map(SharedString::from),
                is_gdk: remote.is_gdk,
                architecture: remote.architecture,
                local_path,
                cache_policy: Default::default(),
                import_after: Some(import_after),
            },
        );
    })?;
    Ok(())
}

fn open_game_dialog(window: &mut Window, cx: &mut App, dialog: GameDialogState) {
    let is_confirm_download = matches!(dialog.kind, GameDialogKind::ConfirmDownload);
    let initial_version = dialog.version.clone();
    let keep_package = cx.try_global::<crate::ui::views::settings::state::SettingsPageState>()
        .is_none_or(|settings| settings.keep_downloaded_packages);
    cx.update_global(|state: &mut DownloadPageState, _cx| {
        let selected_cdn_base = if dialog.is_gdk && dialog.local_path.is_none()
            && game_package::supports_cdn(&dialog.package_id)
        {
            state.game_preferred_cdn_base.clone()
        } else {
            None
        };
        state.game_catalog_cdn_sample = None;
        state.game_detail = None;
        state.game_dialog = Some(dialog.clone());
        state.game_dialog_input = None;
        state.game_dialog_folder_input = None;
        state.game_dialog_scroll = ScrollHandle::new();
        state.game_dialog_cdn_expanded = false;
        state.game_dialog_install_parent = None;
        state.game_dialog_data_location = Default::default();
        state.game_dialog_cdn_loading = false;
        state.game_dialog_cdn_request_id = state.game_dialog_cdn_request_id.wrapping_add(1);
        state.game_dialog_cdn_error = None;
        state.game_dialog_cdn_results.clear();
        state.game_dialog_selected_cdn_base = selected_cdn_base;
        state.game_dialog_keep_package = keep_package;
        state.game_dialog_loader_mode = if dialog.architecture == PackageArchitecture::X64 { LoaderMode::BLoader } else { LoaderMode::Vanilla };
        state.game_dialog_install_levilamina = dialog.architecture == PackageArchitecture::X64;
        state.game_dialog_selected_levilamina_version = dialog
            .levilamina_versions(&state.levilamina_support)
            .into_iter()
            .next()
            .map(SharedString::from)
            .unwrap_or_else(|| SharedString::from(""));
    });
    if is_confirm_download {
        if dialog.is_gdk {
            super::ensure_levilamina_support_loaded(cx);
            refresh_game_dialog_cdn(cx);
        }
        let version_name_label = t!("DownloadPage.install_instance_label");
        let folder_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_placeholder(version_name_label.clone(), cx);
            input.set_value(initial_version.clone(), window, cx);
            input
        });
        cx.update_global(|state: &mut DownloadPageState, _cx| {
            if state.game_dialog_folder_input.is_none() {
                state.game_dialog_folder_input = Some(folder_input);
            }
        });
    }
}

fn local_game_file_path(file_name: &SharedString) -> SharedString {
    let path = file_ops::game_downloads_dir().join(file_name.as_ref());
    SharedString::from(path.to_string_lossy().to_string())
}

pub(super) fn close_game_dialog(cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _cx| {
        state.game_catalog_cdn_sample = None;
        state.game_dialog = None;
        state.game_detail = None;
        state.game_dialog_cdn_expanded = false;
        state.game_dialog_input = None;
        state.game_dialog_folder_input = None;
        state.game_dialog_install_parent = None;
        state.game_dialog_data_location = Default::default();
        state.game_dialog_cdn_loading = false;
        state.game_dialog_cdn_request_id = state.game_dialog_cdn_request_id.wrapping_add(1);
        state.game_dialog_cdn_error = None;
        state.game_dialog_cdn_results.clear();
        state.game_dialog_selected_cdn_base = None;
        state.game_dialog_loader_mode = LoaderMode::BLoader;
        state.game_dialog_install_levilamina = false;
        state.game_dialog_selected_levilamina_version = SharedString::from("");
    });
}

fn reopen_game_dialog_for_redownload(window: &mut Window, cx: &mut App, dialog: GameDialogState) {
    let mut dialog = dialog;
    dialog.kind = GameDialogKind::ConfirmDownload;
    dialog.local_path = None;
    dialog.cache_policy = crate::core::minecraft::game_package::CachePolicy::Refresh;
    open_game_dialog(window, cx, dialog);
}

pub(super) fn sanitize_game_file_name(
    raw_name: &str,
    fallback: &str,
    is_gdk: bool,
) -> SharedString {
    let mut value = raw_name
        .trim()
        .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_");
    while value.ends_with('.') {
        value.pop();
    }
    if value.is_empty() {
        value = fallback.to_string();
    }

    let extension = if is_gdk { ".msixvc" } else { ".appx" };
    if !value.to_ascii_lowercase().ends_with(extension) {
        value.push_str(extension);
    }

    SharedString::from(value)
}

fn sanitize_install_folder_name(raw_name: &str, fallback_file_name: &str) -> SharedString {
    let mut value = raw_name
        .trim()
        .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_");
    while value.ends_with('.') || value.ends_with(' ') {
        value.pop();
    }
    if value.is_empty() {
        let lower = fallback_file_name.to_ascii_lowercase();
        for suffix in [".msixvc", ".appx", ".zip"] {
            if lower.ends_with(suffix) {
                value = fallback_file_name[..fallback_file_name.len() - suffix.len()].to_string();
                break;
            }
        }
        if value.is_empty() {
            value = fallback_file_name.to_string();
        }
    }

    SharedString::from(value)
}

fn can_probe_gdk_version(version: &DownloadRemoteVersion) -> bool {
    version.is_gdk && version.meta_present
        && !matches!(version.archival_status, Some(0 | 1))
        && game_package::supports_cdn(&version.package_id)
}

fn catalog_cdn_sample(state: &DownloadPageState) -> Option<(&SharedString, &SharedString)> {
    state.versions.iter().filter(|version| can_probe_gdk_version(version))
        .max_by(|left, right| left.date.cmp(&right.date))
        .map(|version| (&version.package_id, &version.version))
}

pub(super) fn has_catalog_cdn_sample(state: &DownloadPageState) -> bool {
    state.versions.iter().any(can_probe_gdk_version)
}

pub(super) fn open_catalog_cdn(cx: &mut App) {
    let opened = cx.update_global(|state: &mut DownloadPageState, _| {
        if state.game_dialog.is_some() || state.game_catalog_cdn_sample.is_some() {
            return false;
        }
        let Some((package, version)) = catalog_cdn_sample(state) else { return false; };
        state.game_catalog_cdn_sample = Some((package.clone(), version.clone()));
        state.game_dialog_cdn_loading = false;
        state.game_dialog_cdn_error = None;
        state.game_dialog_cdn_results.clear();
        true
    });
    if opened {
        refresh_game_dialog_cdn(cx);
    }
}

fn active_cdn_package(state: &DownloadPageState) -> Option<&SharedString> {
    state.game_catalog_cdn_sample.as_ref().map(|(package, _)| package).or_else(|| {
        state.game_dialog.as_ref().and_then(|dialog| {
            (dialog.is_gdk && dialog.local_path.is_none() && game_package::supports_cdn(&dialog.package_id) && matches!(dialog.kind, GameDialogKind::ConfirmDownload))
                .then_some(&dialog.package_id)
        })
    })
}

fn cdn_host(base: &str) -> &str {
    base.split_once("://").map_or(base, |(_, host)| host)
}

fn cdn_detail(node: &GameDialogCdnResult, recommended: bool) -> SharedString {
    if let Some(ms) = node.latency_ms {
        let metrics = format!("{ms} ms · {:.1} MiB/s", 62.5 / node.sample_ms.max(1) as f64);
        if recommended { format!("{} · {metrics}", t!("DownloadPage.cdn_recommended")).into() } else { metrics.into() }
    } else if let Some(error) = node.error.as_deref().filter(|e| e.starts_with("HTTP ")) {
        error.split_whitespace().take(2).collect::<Vec<_>>().join(" ").into()
    } else {
        t!("DownloadPage.cdn_failed")
    }
}

fn verified_cdn(state: &DownloadPageState) -> Option<SharedString> {
    let selected = state.game_dialog_selected_cdn_base.as_ref()?;
    state.game_dialog_cdn_results.iter()
        .find(|node| node.latency_ms.is_some() && &node.base == selected)
        .map(|node| node.base.clone())
}

fn show_nodes(show: bool, cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.game_dialog_cdn_expanded = show;
        if let Some(dialog) = state.game_dialog.as_mut() {
            dialog.choosing_icon = false;
        }
        state.game_dialog_scroll.set_offset(point(px(0.), px(0.)));
    });
}

pub(super) fn render_catalog_cdn(c: &ThemeColors, state: &DownloadPageState) -> Option<Div> {
    let colors = c.system_actions();
    let c = &colors;
    let (_, version) = state.game_catalog_cdn_sample.as_ref()?;
    let selected = state.game_preferred_cdn_base.as_ref();
    use crate::ui::components::cdn_node;
    let mut body = v_stack().w_full().min_w(px(0.))
        .child(
            cdn_node::row(
                c, "catalog-cdn-auto", t!("DownloadPage.catalog_cdn_auto"),
                None,
                false, selected.is_none(), true,
            )
                .on_click(|_, _, cx| cx.update_global(|s: &mut DownloadPageState, _| {
                    s.game_preferred_cdn_base = None;
                })),
        );
    body = body.child(div().px(px(8.)).pb(px(10.)).text_size(px(12.)).line_height(px(17.))
        .text_color(c.text_secondary).child(t!("DownloadPage.cdn_help_collapsed")));
    if state.game_dialog_cdn_loading {
        body = body.child(div().text_size(px(13.)).text_color(c.text_secondary)
            .py(px(8.)).child(t!("DownloadPage.cdn_testing")));
    }
    if let Some(error) = &state.game_dialog_cdn_error {
        body = body.child(status_card(c, error.as_ref(), Some(c.danger)));
    }
    for (i, result) in state.game_dialog_cdn_results.iter().enumerate() {
        let base = result.base.clone();
        let measured = result.latency_ms.is_some();
        let row = cdn_node::row(
            c, ("catalog-cdn-node", i), cdn_host(&base).to_owned().into(),
            Some(cdn_detail(result, i == 0)),
            true, selected == Some(&base), measured,
        );
        body = body.child(if measured {
            row.on_click(move |_, _, cx| {
                cx.update_global(|state: &mut DownloadPageState, _| {
                    if state.game_catalog_cdn_sample.is_some() {
                        state.game_preferred_cdn_base = Some(base.clone());
                    }
                })
            })
        } else { row });
    }
    let busy = state.game_dialog_cdn_loading;
    let retest = cdn_node::retest_button(c, "catalog-cdn-retest", t!("DownloadPage.cdn_retest"))
        .when(busy, |button| button.opacity(0.65).cursor_default().tab_index(-1))
        .when(!busy, |button| button.on_click(|_, _, cx| refresh_game_dialog_cdn(cx)));
    Some(dialog::container(c, px(472.)).h(relative(0.73)).max_h(px(520.))
        .child(dialog::title_bar(c, t!("PreviewGallery.scene_25"), close_game_dialog))
        .child(div().flex_none().px(px(23.)).pb(px(7.)).text_size(px(12.)).text_color(c.text_secondary)
            .child(format!("Minecraft {version}")))
        .child(div().id("catalog-cdn-scroll").min_h(px(0.)).flex_1().overflow_y_scroll().px(px(24.)).pb(px(12.)).child(body))
        .child(dialog::actions(c, div(), retest)))
}

pub(super) fn refresh_game_dialog_cdn(cx: &mut App) {
    let package_id = active_cdn_package(cx.global::<DownloadPageState>()).cloned();
    let Some(package_id) = package_id else {
        return;
    };

    let request_id = cx.update_global(|state: &mut DownloadPageState, _cx| {
        if active_cdn_package(state) != Some(&package_id)
            || state.game_dialog_cdn_loading
        {
            return None;
        }
        state.game_dialog_cdn_loading = true;
        state.game_dialog_cdn_request_id = state.game_dialog_cdn_request_id.wrapping_add(1);
        state.game_dialog_cdn_error = None;
        state.game_dialog_cdn_results.clear();
        Some(state.game_dialog_cdn_request_id)
    });
    let Some(request_id) = request_id else {
        return;
    };

    cx.spawn(async move |cx| {
        let request_package_id = package_id.clone();
        let response = cx
            .background_spawn(async move {
                let url = reqwest::Url::parse(&package_id).map_err(|error| error.to_string())?;
                crate::utils::network::probe_gdk_asset_cdns(game_package::cdn_nodes(&url))
            })
            .await;

        match response {
            Ok(result) => {
                let _ = cx.update_global(|state: &mut DownloadPageState, _cx| {
                    if state.game_dialog_cdn_request_id != request_id
                        || active_cdn_package(state) != Some(&request_package_id)
                    {
                        return;
                    }
                    state.game_dialog_cdn_loading = false;
                    state.game_dialog_cdn_error = None;
                    let selected = if state.game_catalog_cdn_sample.is_some() {
                        &mut state.game_preferred_cdn_base
                    } else {
                        &mut state.game_dialog_selected_cdn_base
                    };
                    if !result.iter().any(|node| node.error.is_none()
                        && selected.as_deref() == Some(node.base.as_str())) {
                        *selected = None;
                    }
                    state.game_dialog_cdn_results = result
                        .into_iter()
                        .map(|item| GameDialogCdnResult {
                            base: SharedString::from(item.base),
                            url: SharedString::from(item.url),
                            sample_ms: item.sample_ms,
                            latency_ms: item.latency_ms,
                            error: item.error.map(SharedString::from),
                        })
                        .collect();
                });
            }
            Err(error) => {
                let _ = cx.update_global(|state: &mut DownloadPageState, _cx| {
                    if state.game_dialog_cdn_request_id != request_id
                        || active_cdn_package(state) != Some(&request_package_id)
                    {
                        return;
                    }
                    state.game_dialog_cdn_loading = false;
                    state.game_dialog_cdn_error = Some(SharedString::from(error));
                });
            }
        }
    })
    .detach();
}

fn channel_label(_i18n: &I18n, version_type: i32) -> SharedString {
    match version_type {
        0 => t!("Catalog.channel_release"),
        1 => SharedString::from("Beta"),
        _ => t!("Catalog.channel_preview"),
    }
}

fn start_game_operation(
    cx: &mut App,
    dialog: GameDialogState,
    install_folder_override: Option<SharedString>,
    selected_cdn_base: Option<SharedString>,
    levilamina_version: Option<String>,
) {
    let package_id = dialog.package_id.clone();
    let file_name = sanitize_game_file_name(
        dialog.file_name.as_ref(),
        dialog.version.as_ref(),
        dialog.is_gdk,
    );
    let install_folder = sanitize_install_folder_name(
        install_folder_override
            .as_ref()
            .map(SharedString::as_ref)
            .unwrap_or(""),
        file_name.as_ref(),
    );
    let mut request = match build_game_install_request(
        &dialog,
        file_name.as_ref(),
        install_folder.as_ref(),
        selected_cdn_base.as_deref(),
        levilamina_version,
    ) {
        Ok(request) => request,
        Err(error) => {
            let message = if error == "missing_gdk_source" {
                t!("DownloadPage.missing_gdk_source")
            } else {
                SharedString::from(error)
            };
            toast::error(cx, message);
            return;
        }
    };
    if let Some(path) = dialog.icon {
        match crate::assets::asset_source::load_image_asset(path)
            .and_then(|asset| asset.ok_or_else(|| anyhow::anyhow!("Missing asset: {path}")))
        {
            Ok(bytes) => request.icon_png = Some(Arc::from(bytes.as_ref())),
            Err(error) => {
                toast::error(cx, SharedString::from(error.to_string()));
                return;
            }
        }
    }
    request.loader_mode = cx.global::<DownloadPageState>().game_dialog_loader_mode;
    request.install_parent = cx
        .global::<DownloadPageState>()
        .game_dialog_install_parent
        .clone();
    request.data_location = cx
        .global::<DownloadPageState>()
        .game_dialog_data_location
        .clone();
    request.keep_downloaded_package = cx.global::<DownloadPageState>().game_dialog_keep_package;

    close_game_dialog(cx);

    let (launch_ready, launch_version) = dialog
        .import_after
        .as_ref()
        .filter(|followup| followup.launch)
        .map_or((None, None), |_| {
            let (send, receive) = tokio::sync::oneshot::channel();
            (Some(send), Some(receive))
        });
    let task_id = match crate::core::minecraft::install::start(request, launch_ready) {
        Ok(task_id) => task_id,
        Err(error) => {
            toast::error(cx, SharedString::from(error));
            return;
        }
    };
    if let Some(launch_version) = launch_version {
        cx.spawn(async move |cx| {
            if let Ok(version) = launch_version.await {
                let _ = cx.update(|cx| {
                    if crate::ui::hooks::launcher::start((&version).into(), cx).is_none() {
                        toast::error(cx, t!("Import.auto_launch_failed"));
                    }
                });
            }
        })
        .detach();
    }
    let task_key = SharedString::from(task_id.to_string());
    let task_snapshot = task_manager::snapshot_arc(task_id.as_ref());
    cx.update_global(|state: &mut DownloadPageState, _cx| {
        state.operations_by_package.insert(
            package_id.clone(),
            crate::ui::views::download::state::DownloadOperation {
                package_id,
                file_name,
                task_id: task_key,
            },
        );
        if let Some(task_snapshot) = task_snapshot {
            state
                .task_snapshots
                .insert(task_snapshot.id.clone(), task_snapshot);
        }
    });
}

fn download_package_only(cx: &mut App, dialog: GameDialogState) {
    use crate::core::minecraft::game_package::{Acquisition, acquire};
    let package_id = dialog.package_id.clone();
    let file_name = sanitize_game_file_name(&dialog.file_name, &dialog.version, dialog.is_gdk);
    let cdn = verified_cdn(cx.global::<DownloadPageState>());
    let request = match build_game_install_request(&dialog, &file_name, "", cdn.as_deref(), None) {
        Ok(request) => request,
        Err(error) => {
            toast::error(cx, SharedString::from(error));
            return;
        }
    };
    close_game_dialog(cx);
    cx.spawn(async move |cx| {
        let result = gpui_tokio::Tokio::spawn_result(cx, async move {
            acquire(&request.package, request.cache_policy).await.map_err(anyhow::Error::msg)
        }).await;
        let _ = cx.update(|cx| match result {
            Ok(Acquisition::Cached(path)) => {
                cx.update_global(|state: &mut DownloadPageState, _| {
                    state.local_files.insert(file_name.clone());
                    state.local_path_by_package.insert(package_id.clone(), path.to_string_lossy().into_owned().into());
                });
                toast::success(cx, t!("Catalog.saved"));
            }
            Ok(Acquisition::Downloading(task)) => {
                let snapshot = task_manager::snapshot_arc(task.as_ref());
                let failure = cx.update_global(|state: &mut DownloadPageState, _| {
                    state.operations_by_package.insert(package_id.clone(), super::state::DownloadOperation {
                        package_id: package_id.clone(),
                        file_name: file_name.clone(),
                        task_id: SharedString::from(task.to_string()),
                    });
                    snapshot.and_then(|snapshot| super::apply_task_event_to_download_state(
                        state, task_manager::TaskEvent::Updated(snapshot),
                    ))
                });
                if let Some((_, message)) = failure { toast::error(cx, message); }
            }
            Err(error) => { toast::error(cx, SharedString::from(error.to_string())); }
        });
    }).detach();
}

fn build_game_install_request(
    dialog: &GameDialogState,
    file_name: &str,
    install_folder: &str,
    selected_cdn_base: Option<&str>,
    levilamina_version: Option<String>,
) -> Result<crate::core::minecraft::install::GameInstallRequest, String> {
    use crate::core::minecraft::game_package::{GamePackageSource, Package};
    use crate::core::minecraft::install::GameInstallRequest;

    let source = if let (true, Some(base)) = (dialog.is_gdk, selected_cdn_base) {
        GamePackageSource::gdk_on_cdn(&dialog.package_id, base)?
    } else {
        GamePackageSource::catalog(&dialog.package_id, dialog.is_gdk)?
    };

    Ok(GameInstallRequest {
        loader_mode: Default::default(),
        package_key: dialog.package_id.to_string(),
        version_label: dialog.version.to_string(),
        install_folder: install_folder.to_string(),
        install_parent: None,
        data_location: Default::default(),
        package: Package {
            source,
            file_name: file_name.to_owned(),
            md5: dialog.md5.as_ref().map(ToString::to_string),
        },
        cache_policy: dialog.cache_policy,
        icon_png: None,
        keep_downloaded_package: true,
        levilamina_version,
        levilamina_mod: None,
        content_import: dialog
            .import_after
            .as_ref()
            .map(|followup| followup.content.clone()),
    })
}

fn delete_game_local_file(cx: &mut App, dialog: GameDialogState) {
    close_game_dialog(cx);

    let package_id = dialog.package_id.clone();
    let file_name = dialog.file_name.clone();

    cx.spawn(async move |cx| {
        if let Err(error) = crate::core::minecraft::game_package::delete_cached(&file_name).await {
            let _ = cx.update(|cx| toast::error(cx, SharedString::from(error)));
            return;
        }

        if let Err(err) = cx.update_global(|state: &mut DownloadPageState, _cx| {
            state.local_path_by_package.remove(&package_id);
            state.local_files.remove(&file_name);
        }) {
            warn!("update_global failed: {err:?}");
        }
    })
    .detach();
}

fn render_local_actions_dialog(colors: &ThemeColors, i18n: &I18n, dialog: GameDialogState) -> Div {
    use crate::ui::components::tooltip::Tooltip;
    let path = dialog.local_path.clone().unwrap_or_else(|| local_game_file_path(&dialog.file_name));
    let file = std::path::Path::new(path.as_ref()).file_name()
        .and_then(|name| name.to_str()).unwrap_or(dialog.file_name.as_ref()).to_owned();
    let folder = Tooltip::new(t!("LauncherSettings.logs.open")).attach(
        button::icon_action(colors, "game-package-folder", lucide_gpui::icon!(folder_open))
            .rounded_full()
            .on_click(move |event, _, cx| {
                if !event.standard_click() { return; }
                let path = path.clone();
                cx.spawn(async move |_cx| {
                    let target = std::path::Path::new(path.as_ref())
                        .parent().map(|value| value.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.to_string());
                    let _ = crate::utils::open_path::open(target).await;
                    Ok::<(), anyhow::Error>(())
                }).detach();
            }),
    );
    let identity = version_identity(colors, dialog.version_type, dialog.version.clone(),
        channel_label(i18n, dialog.version_type), dialog.is_gdk, Some(file));
    let action = |id: &'static str, icon: &'static str, title: SharedString, detail: SharedString,
                  color: Hsla, separated: bool| {
        button::selectable(colors, id).flex().items_center().w_full().min_w(px(0.))
            .py(px(13.)).px(px(13.)).gap(px(12.))
            .when(separated, |row| row.border_t_1().border_color(colors.border))
            .child(themed_icon(icon, 17., color).flex_none())
            .child(v_stack().flex_1().min_w(px(0.)).gap(px(3.))
                .child(div().text_size(px(14.)).text_color(color).font_weight(FontWeight::MEDIUM).child(title))
                .child(div().text_size(px(12.)).text_color(colors.text_secondary)
                    .whitespace_normal().child(detail)))
            .child(themed_icon(lucide_gpui::icon!(chevron_right), 14., colors.text_muted).flex_none())
    };
    let install = dialog.clone();
    let redownload = dialog.clone();
    let actions = crate::ui::components::game_install::options(colors).flex_none().overflow_hidden()
        .child(action("game-local-install", lucide_gpui::icon!(download),
            t!("DownloadPage.local_install"), t!("DownloadPage.local_install_desc"),
            colors.system_actions().accent_text, false)
            .on_click(move |event, window, cx| {
                if event.standard_click() {
                    open_game_dialog(window, cx, GameDialogState {
                        kind: GameDialogKind::ConfirmDownload, ..install.clone()
                    });
                }
            }))
        .child(action("game-local-redownload", lucide_gpui::icon!(rotate_cw),
            t!("DownloadPage.redownload"), t!("DownloadPage.redownload_desc"),
            colors.text_primary, true)
            .on_click(move |event, window, cx| {
                if event.standard_click() { reopen_game_dialog_for_redownload(window, cx, redownload.clone()); }
            }))
        .child(action("game-local-delete", lucide_gpui::icon!(trash_2),
            t!("DownloadPage.delete_local_package"), t!("DownloadPage.delete_local_package_desc"),
            colors.danger, true)
            .on_click(move |event, window, cx| {
                if event.standard_click() {
                    open_game_dialog(window, cx, GameDialogState {
                        kind: GameDialogKind::ConfirmDelete, ..dialog.clone()
                    });
                }
            }));
    dialog::container(colors, px(528.))
        .child(dialog::title_bar(colors, t!("DownloadPage.local_package_actions_title"), close_game_dialog))
        .child(identity.flex_none().px(px(24.)).pb(px(14.)).child(folder))
        .child(div().id("game-local-actions-scroll").min_h(px(0.)).overflow_y_scroll()
            .px(px(24.)).pb(px(20.)).child(actions))
}

fn render_game_loader_choice(
    colors: &ThemeColors,
    width: Pixels,
    versions: Vec<String>,
    mode: LoaderMode,
    install: bool,
    selected_version: &str,
) -> Dropdown {
    let optional = usize::from(mode != LoaderMode::PreLoader);
    let selected = if install && !versions.is_empty() {
        versions.iter().position(|version| version == selected_version).unwrap_or(0) + optional
    } else {
        0
    };
    let mut options = Vec::new();
    if optional == 1 {
        options.push(DropdownOption::from(t!("LoaderMode.none")));
    }
    options.extend(versions.iter().map(|version| {
        DropdownOption::from(SharedString::from(version.clone()))
    }));
    let label = options[selected].label.clone();
    Dropdown::new(
        "game-dialog-loader-choice",
        colors,
        width,
        label,
        options,
        selected,
        !versions.is_empty(),
        move |index, _, cx| {
            let selected = index.checked_sub(optional).and_then(|index| versions.get(index));
            cx.update_global(|state: &mut DownloadPageState, _| {
                if mode == LoaderMode::BLoader {
                    state.game_dialog_install_levilamina = selected.is_some();
                }
                if let Some(version) = selected {
                    state.game_dialog_selected_levilamina_version = SharedString::from(version.as_str());
                }
            });
        },
    )
    .with_height(px(34.))
}

fn select_install_icon(path: Option<&'static str>, cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        if let Some(dialog) = state.game_dialog.as_mut() {
            dialog.icon = path;
            dialog.choosing_icon = false;
        }
    });
}

fn install_icon_choices(
    colors: &ThemeColors,
    i18n: &I18n,
    width: Pixels,
    selected: &'static str,
) -> Div {
    use crate::ui::components::{instance::BUILTIN_ICONS, tooltip::Tooltip};
    let columns = if width >= px(400.) { 8 } else { 6 };
    let gap = px(6.);
    let cell = ((width + gap) / columns as f32 - gap).max(px(0.));
    let accent = colors.system_actions().accent;
    v_stack().gap(px(8.))
        .child(h_stack().items_center().justify_between()
            .child(crate::ui::components::game_install::field_label(t!("TopNav.icon_builtin")))
            .child(button::selectable(colors, "install-icon-default")
                .text_size(px(12.)).text_color(colors.system_actions().accent_text)
                .rounded(px(6.)).px(px(6.)).py(px(4.)).child(t!("TopNav.icon_default"))
                .on_click(|_, _, cx| select_install_icon(None, cx))))
        .children(BUILTIN_ICONS.chunks(columns).enumerate().map(|(row, icons)| {
            h_stack().gap(gap).children(icons.iter().enumerate().map(|(column, preset)| {
                let path = preset.path;
                Tooltip::new(preset.name(i18n)).attach(
                    button::selectable(colors, ("install-icon", row * columns + column))
                        .size(cell).rounded(px(10.)).border_2()
                        .border_color(if path == selected { accent } else { transparent_black() })
                        .flex().items_center().justify_center()
                        .child(img(path).size((cell - px(12.)).max(px(0.))).object_fit(ObjectFit::Contain))
                        .on_click(move |_, _, cx| select_install_icon(Some(path), cx)),
                )
            }))
        }))
}

pub(super) fn render_game_dialog(
    colors: &ThemeColors,
    i18n: &I18n,
    dialog: GameDialogState,
    folder_name_input: Option<&Entity<InputState>>,
    scroll_handle: &ScrollHandle,
    window: &Window,
    install_parent: Option<std::path::PathBuf>,
    data_location: &crate::core::minecraft::paths::GameDataLocation,
    cdn_loading: bool,
    cdn_error: Option<SharedString>,
    cdn_results: Vec<GameDialogCdnResult>,
    selected_cdn_base: Option<SharedString>,
    cdn_expanded: bool,
    loader_versions: Vec<String>,
    loader_mode: LoaderMode,
    install_levilamina: bool,
    selected_levilamina_version: SharedString,
    keep_downloaded_package: bool,
) -> Div {
    if matches!(dialog.kind, GameDialogKind::LocalActions) {
        return render_local_actions_dialog(colors, i18n, dialog);
    }

    let is_local_install_confirm =
        matches!(dialog.kind, GameDialogKind::ConfirmDownload) && dialog.local_path.is_some();
    let title = match dialog.kind {
        GameDialogKind::ConfirmDownload if is_local_install_confirm => {
            t!("DownloadPage.local_install")
        }
        GameDialogKind::ConfirmDownload => t!("TopNav.install_game_version"),
        GameDialogKind::ConfirmDelete => t!("DownloadPage.delete_local_confirm_title"),
        GameDialogKind::LocalActions => unreachable!("local actions dialog is rendered separately"),
    };
    let subtitle = match dialog.kind {
        GameDialogKind::ConfirmDownload => SharedString::default(),
        GameDialogKind::ConfirmDelete => t!("DownloadPage.delete_local_package_desc"),
        GameDialogKind::LocalActions => unreachable!("local actions dialog is rendered separately"),
    };

    use crate::ui::components::game_install;
    let is_install = matches!(dialog.kind, GameDialogKind::ConfirmDownload);
    let show_modes = cfg!(windows) && dialog.is_gdk && matches!(dialog.architecture, PackageArchitecture::X64 | PackageArchitecture::Arm64) && is_install;
    let has_data_location = loader_mode == LoaderMode::BLoader &&
        cfg!(any(windows, target_os = "linux")) && dialog.is_gdk && is_install;
    let layout = game_install::Layout::new(window.viewport_size(), is_install, has_data_location);
    let field_width = layout.width - layout.inset * 2. - px(2.);
    let location_width = layout.location_width;
    let field_height = px(34.);
    let folder_name_editor = folder_name_input.filter(|_| is_install).map(|input| {
        let label = game_install::field_label(t!("DownloadPage.install_instance_label"));
        let editor = Input::new(input).neutral_shell();
        if field_width >= px(364.) {
            h_stack().items_center().gap(px(12.))
                .child(label.flex_1())
                .child(editor.w(field_width - px(116.)))
        } else {
            v_stack().gap(px(6.)).child(label).child(editor.w(field_width))
        }
    });
    let locations = is_install.then(|| {
        let (install, path) = render_install_location(
            colors, window, install_parent, location_width, field_height, field_width,
        );
        let data = has_data_location.then(|| {
            crate::ui::components::game_data_location::render_with_size(
                colors, data_location, None, location_width, field_height,
                |location, cx| {
                    cx.update_global(|state: &mut DownloadPageState, _| {
                        state.game_dialog_data_location = location;
                    });
                },
            )
        });
        layout.form_locations(install, path, data)
    });

    let delete_notice = matches!(dialog.kind, GameDialogKind::ConfirmDelete).then(|| {
        div()
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .border_1()
            .border_color(Hsla {
                a: 0.18,
                ..colors.danger
            })
            .bg(Hsla {
                a: 0.08,
                ..colors.danger
            })
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_primary)
                    .child(t!("DownloadPage.delete_local_confirm_desc")),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(colors.text_secondary)
                    .child(t!("DownloadPage.delete_local_confirm_warning")),
            )
            .into_any_element()
    });

    let mode_panel = show_modes.then(|| {
        use crate::ui::components::tabs::{TabItem, Tabs, segmented_colors};
        let available = dialog.architecture == PackageArchitecture::X64 && !loader_versions.is_empty();
        let change = |mode, cx: &mut App| {
            cx.update_global(|state: &mut DownloadPageState, _| {
                if state.game_dialog_loader_mode == mode { return; }
                state.game_dialog_loader_mode = mode;
            });
        };
        let picker = if field_width < px(412.) {
            game_install::loader_picker(colors, field_width, loader_mode, available, true, change)
                .with_height(field_height).into_any_element()
        } else {
            let mut choices = vec![
                (LoaderMode::BLoader, "BLoader".into()),
                (LoaderMode::Vanilla, t!("DownloadPage.install_vanilla_loader")),
            ];
            if available {
                choices.insert(1, (LoaderMode::PreLoader, t!("LoaderMode.direct")));
            }
            let width = (field_width - px(8.)) / choices.len() as f32;
            let items = choices.into_iter().map(|(mode, label)| {
                TabItem::new(format!("install-mode-{mode:?}"), label, mode == loader_mode,
                    move |_, cx| change(mode, cx))
            }).collect();
            Tabs::new("install-mode", &segmented_colors(colors), items)
                .reference_segment().interruptible_indicator().height(field_height).item_width(width).into_any_element()
        };
        v_stack().gap(px(6.))
            .child(game_install::field_label(t!("LoaderMode.title")))
            .child(picker)
            .when(dialog.architecture == PackageArchitecture::Arm64 && loader_mode == LoaderMode::BLoader, |panel| panel.child(div().text_size(px(12.)).text_color(colors.text_secondary).child(t!("BLoaderRuntime.armExperimental"))))
            .child(game_install::loader_notice(colors, loader_mode).px(px(0.)).py(px(0.)))
    });
    let loader_panel = (is_install && loader_mode != LoaderMode::Vanilla && !loader_versions.is_empty()).then(|| {
        h_stack().items_center().gap(px(10.)).child("LeviLamina")
            .child(render_game_loader_choice(colors, layout.control_width, loader_versions,
                loader_mode, install_levilamina, &selected_levilamina_version))
    });

    let cdn_panel = (dialog.is_gdk
        && game_package::supports_cdn(&dialog.package_id)
        && matches!(dialog.kind, GameDialogKind::ConfirmDownload)
        && dialog.local_path.is_none())
    .then(|| {
        let summary = if cdn_loading {
            t!("DownloadPage.cdn_testing")
        } else if let Some(selected) = selected_cdn_base.as_ref() {
            SharedString::from(cdn_host(selected).to_owned())
        } else {
            t!("DownloadPage.catalog_cdn_auto")
        };
        let nodes = (cdn_expanded && (cdn_loading || !cdn_results.is_empty())).then(|| {
            let mut list = game_install::options(colors).flex_none().overflow_hidden()
                .child(crate::ui::components::cdn_node::row(
                    colors, "game-cdn-auto", t!("DownloadPage.catalog_cdn_auto"), None,
                    false, selected_cdn_base.is_none(), true,
                ).on_click(|_, _, cx| cx.update_global(|state: &mut DownloadPageState, _| {
                    state.game_dialog_selected_cdn_base = None;
                })));
            if cdn_results.is_empty() && cdn_loading {
                for (index, base) in GDK_CDN_BASES.iter().enumerate() {
                    list = list.child(crate::ui::components::cdn_node::row(
                        colors, ("game-cdn-pending", index), SharedString::from(cdn_host(base).to_owned()),
                        None, true, false, false,
                    ));
                }
            }
            for (index, result) in cdn_results.iter().enumerate() {
                let base = result.base.clone();
                let measured = result.latency_ms.is_some();
                let row = crate::ui::components::cdn_node::row(
                    colors, ("game-cdn-node", index), cdn_host(&base).to_owned().into(),
                    Some(cdn_detail(result, index == 0)),
                    true, selected_cdn_base.as_ref() == Some(&base), measured,
                );
                let row = if measured {
                    row.on_click(move |event, _, cx| {
                        if !event.standard_click() { return; }
                        cx.update_global(|state: &mut DownloadPageState, _| {
                            state.game_dialog_selected_cdn_base = Some(base.clone());
                        });
                    })
                } else if let Some(error) = &result.error {
                    crate::ui::components::tooltip::Tooltip::new(error.clone()).attach(row)
                } else { row };
                list = list.child(row);
            }
            game_install::node_list(list)
        });
        if cdn_expanded {
            return v_stack().gap(px(12.))
                .child(h_stack().items_center().justify_between()
                    .child(button::back_link(colors, "cdn-back", t!("common.back"))
                        .on_click(|_, _, cx| show_nodes(false, cx)))
                    .child(crate::ui::components::cdn_node::retest_button(colors, "game-cdn-retest", t!("DownloadPage.cdn_retest"))
                        .when(cdn_loading, |b| b.opacity(0.55).cursor_default().tab_index(-1))
                        .when(!cdn_loading, |b| b.on_click(|_, _, cx| refresh_game_dialog_cdn(cx)))))
                .child(div().text_size(px(12.)).line_height(px(18.)).text_color(colors.text_secondary)
                    .child(t!("DownloadPage.cdn_help_collapsed")))
                .children(nodes)
                .children(cdn_error.map(|error| div().text_size(px(12.)).text_color(colors.danger).child(error)));
        }
        let best = cdn_results.iter().find(|node| node.latency_ms.is_some());
        game_install::options(colors).overflow_hidden()
            .child(game_install::cdn_disclosure(colors, summary)
                .on_click(|_, _, cx| show_nodes(true, cx)))
            .child(div().border_t_1().border_color(colors.border).child(if let Some(node) = best {
                let base = node.base.clone();
                let selected = selected_cdn_base.as_ref() == Some(&base);
                let accent = colors.system_actions().accent_text;
                button::selectable(colors, "game-cdn-recommended")
                    .flex().items_center().gap(px(9.)).px(px(14.)).min_h(px(40.)).flex_wrap()
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(accent)
                        .child(t!("DownloadPage.cdn_recommended")))
                    .child(div().min_w(px(0.)).flex_1().truncate().child(cdn_host(&base).to_owned()))
                    .child(div().text_color(colors.text_secondary).text_size(px(12.)).child(cdn_detail(node, false)))
                    .child(themed_icon(if selected { lucide_gpui::icon!(circle_check) } else { lucide_gpui::icon!(circle) },
                        16., if selected { accent } else { colors.text_muted }))
                    .on_click(move |event, _, cx| {
                        if event.standard_click() {
                            cx.update_global(|state: &mut DownloadPageState, _| {
                                state.game_dialog_selected_cdn_base = (!selected).then(|| base.clone());
                            });
                        }
                    }).into_any_element()
            } else {
                div().h(px(40.)).flex().items_center().px(px(14.)).text_size(px(12.)).text_color(colors.text_secondary)
                    .child(if cdn_loading { t!("DownloadPage.cdn_testing") } else { t!("DownloadPage.cdn_unavailable") })
                    .into_any_element()
            }))
    });

    let icon = dialog.icon.unwrap_or_else(|| game_icon(dialog.version_type));
    let version_summary = is_install.then(|| {
        let image = img(icon).size(px(42.)).flex_none().rounded(px(10.)).object_fit(ObjectFit::Contain);
        let artwork = if cdn_expanded {
            image.into_any_element()
        } else {
            crate::ui::components::tooltip::Tooltip::new(t!("TopNav.edit_icon")).attach(
                button::selectable(colors, "install-edit-icon")
                    .relative().flex_none().size(px(46.)).rounded(px(12.)).border_2()
                    .border_color(if dialog.choosing_icon { colors.system_actions().accent } else { transparent_black() })
                    .child(image)
                    .child(div().absolute().right(px(-4.)).bottom(px(-4.)).size(px(20.))
                        .rounded_full().border_1().border_color(colors.border).bg(colors.paper)
                        .flex().items_center().justify_center()
                        .child(themed_icon(lucide_gpui::icon!(pencil), 11., colors.text_primary)))
                    .on_click(|_, _, cx| cx.update_global(|state: &mut DownloadPageState, _| {
                        if let Some(dialog) = state.game_dialog.as_mut() {
                            dialog.choosing_icon = !dialog.choosing_icon;
                            state.game_dialog_scroll.set_offset(point(px(0.), px(0.)));
                        }
                    })),
            ).into_any_element()
        };
        layout.heading(colors, artwork,
            if cdn_expanded { t!("DownloadPage.cdn_nodes") } else { title.clone() },
            format!("Minecraft {} · {} · {}", dialog.version, channel_label(i18n, dialog.version_type),
                if dialog.is_gdk { "GDK" } else { "UWP" }).into())
    });
    let keep_package = (is_install && dialog.local_path.is_none()).then(|| {
        h_stack().items_center().justify_between().gap(px(12.))
            .child(t!("GameSettings.keep_downloaded_game_package"))
            .child(crate::ui::components::toggle_switch::ToggleSwitch::new(
                "game-install-keep-package", colors, keep_downloaded_package, |cx| {
                    cx.update_global(|state: &mut DownloadPageState, _| {
                        state.game_dialog_keep_package = !state.game_dialog_keep_package;
                    });
                },
            ))
    });
    let body = v_stack().flex_none().gap(px(if is_install { 12. } else { 16. })).text_size(px(13.))
        .when(is_install && !cdn_expanded, |body| body
            .when(dialog.choosing_icon, |body| body.child(install_icon_choices(colors, i18n, field_width, icon)))
            .children(folder_name_editor)
            .children(locations)
            .children(mode_panel)
            .when(loader_panel.is_some() || keep_package.is_some(), |body| body.child(
                h_stack().w_full().items_center().justify_between().flex_wrap().gap(px(12.))
                    .children(loader_panel)
                    .children(keep_package)
            )))
        .children(delete_notice)
        .children(cdn_panel.map(IntoElement::into_any_element))
        .children(dialog.local_path.clone().map(|path| {
            let local_path_string = path.to_string();
            div().text_size(px(13.)).text_color(colors.text_secondary)
                .child(t!("DownloadPage.local_file", path = &local_path_string))
        }));

    let footer = match dialog.kind {
        GameDialogKind::ConfirmDownload if cdn_expanded => game_install::footer()
            .child(render_dialog_button(&colors.system_actions(), t!("common.confirm"), true,
                |_, cx| show_nodes(false, cx))),
        GameDialogKind::ConfirmDownload => game_install::footer()
            .when(dialog.local_path.is_none() && dialog.import_after.is_none(), |actions| {
                let transfer = dialog.clone();
                actions.child(render_dialog_button(
                    colors, t!("TopNav.download_only"), false,
                    move |_, cx| download_package_only(cx, transfer.clone()),
                ))
            })
            .when(dialog.local_path.is_some() || dialog.import_after.is_some(), |actions| {
                actions.child(render_dialog_button(
                    colors, t!("common.cancel"), false,
                    |_, cx| close_game_dialog(cx),
                ))
            })
            .child(div().flex_1())
            .child(render_dialog_button(
                &colors.system_actions(),
                if let Some(followup) = &dialog.import_after {
                    if followup.launch {
                        t!("Import.download_launch_action")
                    } else {
                        t!("Import.download_action")
                    }
                } else {
                    t!("DownloadPage.start_install")
                },
                true,
                {
                    let dialog = dialog.clone();
                    let folder_name_input = folder_name_input.cloned();
                    move |_window, cx| {
                        let folder_name_override = folder_name_input
                            .as_ref()
                            .map(|input| input.read(cx).value());
                        let selected_cdn_base = cx.read_global(|state: &DownloadPageState, _cx| {
                            verified_cdn(state)
                        });
                        let levilamina_version =
                            cx.read_global(|state: &DownloadPageState, _cx| {
                                if !state.install_levilamina() {
                                    return None;
                                }
                                let versions =
                                    dialog.levilamina_versions(&state.levilamina_support);
                                let index = versions
                                    .iter()
                                    .position(|version| {
                                        version
                                            == state
                                                .game_dialog_selected_levilamina_version
                                                .as_ref()
                                    })
                                    .unwrap_or(0);
                                versions.into_iter().nth(index)
                            });
                        start_game_operation(
                            cx,
                            dialog.clone(),
                            folder_name_override,
                            selected_cdn_base,
                            levilamina_version,
                        )
                    }
                },
            )),
        GameDialogKind::ConfirmDelete => crate::ui::components::game_install::footer()
            .child(dialog::confirm_cancel_button(colors, "game-delete-cancel", t!("common.cancel"))
                .on_click({
                    let dialog = dialog.clone();
                    move |event, window, cx| {
                        if event.standard_click() {
                            open_game_dialog(window, cx, GameDialogState {
                                kind: GameDialogKind::LocalActions, ..dialog.clone()
                            });
                        }
                    }
                }))
            .child(dialog::confirm_danger_button(colors, "game-delete-confirm", t!("DownloadPage.delete_local_confirm"))
                .on_click({
                    let dialog = dialog.clone();
                    move |event, _, cx| {
                        if event.standard_click() { delete_game_local_file(cx, dialog.clone()); }
                    }
                })),
        GameDialogKind::LocalActions => unreachable!("local actions dialog is rendered separately"),
    };

    layout.shell(colors, is_install, title, subtitle, version_summary, body, footer,
        scroll_handle, close_game_dialog)
}

fn compact_install_path(path: &str, fits: impl Fn(&str) -> bool) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if fits(path) {
        return path.to_owned();
    }
    let mut boundaries: Vec<_> = path.grapheme_indices(true).map(|(i, _)| i).collect();
    let count = boundaries.len();
    boundaries.push(path.len());
    // Reserve more space for the final folders, which distinguish similar installations.
    let candidate = |keep: usize| {
        let head = (keep * 2 + 2) / 5;
        (&path[..boundaries[head]], &path[boundaries[count - (keep - head)]..])
    };
    let mut low = 0;
    let mut high = count;
    while low + 1 < high {
        let mid = (low + high) / 2;
        let (start, end) = candidate(mid);
        if fits(&format!("{start}…{end}")) {
            low = mid;
        } else {
            high = mid;
        }
    }
    let (start, end) = candidate(low);
    let separators = ['/', '\\'];
    let prefix = start.rfind(separators).map(|i| &start[..=i]);
    let suffix = end.find(separators).map(|i| &end[i..]);
    if let (Some(prefix), Some(suffix)) = (prefix, suffix)
        && suffix.len() > 1 && prefix.len() + suffix.len() >= (start.len() + end.len()) / 2
    {
        return format!("{prefix}…{suffix}");
    }
    format!("{start}…{end}")
}

fn render_install_location(
    colors: &ThemeColors,
    window: &Window,
    parent: Option<std::path::PathBuf>,
    width: Pixels,
    height: Pixels,
    path_width: Pixels,
) -> (Div, AnyElement) {
    use crate::core::version::locations;

    let config = crate::config::settings::read()
        .map(|config| config.game)
        .unwrap_or_default();
    let selected = parent.as_deref().or_else(|| {
        config
            .install_directory
            .as_deref()
            .filter(|path| path.is_absolute())
    });
    let directory = selected
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(locations::default_root);
    let directory_text: SharedString = directory.display().to_string().into();
    let style = window.text_style();
    let visible_path = compact_install_path(&directory_text, |text| {
        window.text_system()
            .layout_line(text.to_owned(), px(12.), &[style.to_run(text.len())], None)
            .width <= path_width - px(2.)
    });
    let path_text = crate::ui::components::tooltip::Tooltip::new(directory_text).attach(div()
        .id("game-install-directory-path")
        .text_size(px(12.))
        .text_color(colors.text_secondary)
        .min_w(px(0.))
        .truncate()
        .child(visible_path)).into_any_element();
    let frame = div().flex().flex_col().gap(px(6.)).child(
        div()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(t!("DownloadPage.install_location")),
    );

    if !config.install_directories.is_empty() {
        return (frame
            .child(crate::ui::components::game_directory_picker::dropdown(
                colors,
                "game-install-directory",
                width,
                &config.install_directories,
                selected,
                select_install_parent,
            ).with_height(height)), path_text);
    }

    // Without any named locations, keep the native picker one click away.
    // A compact reset action avoids squeezing two translated labels into one field.
    let picker = h_stack().w(width).items_center().gap(px(6.))
        .child(command(colors, "game-install-choose-directory", false)
            .h(height).flex_1().min_w(px(0.)).justify_start().px(px(10.))
            .child(themed_icon(lucide_gpui::icon!(folder_open), 16., colors.text_secondary).flex_none())
            .child(div().min_w(px(0.)).truncate().child(t!("DownloadPage.choose_install_location")))
            .on_click(|event, window, cx| {
                if event.standard_click()
                    && let Some(path) = crate::utils::file_picker::pick_directory_path(window)
                {
                    select_install_parent(path.into(), cx);
                }
            }))
        .when(parent.is_some(), |picker| {
            let reset = button::icon_action(colors, "game-install-default-directory", lucide_gpui::icon!(rotate_ccw))
                .size(height)
                .on_click(|event, _, cx| {
                    if event.standard_click() {
                        cx.update_global(|state: &mut DownloadPageState, _| {
                            state.game_dialog_install_parent = None
                        });
                    }
                });
            picker.child(crate::ui::components::tooltip::Tooltip::new(
                t!("DownloadPage.default_install_location"),
            ).attach(reset))
        });
    (frame.child(picker), path_text)
}

fn select_install_parent(path: std::path::PathBuf, cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.game_dialog_install_parent = Some(path)
    });
}

fn render_dialog_button<F>(
    colors: &ThemeColors,
    label: SharedString,
    primary: bool,
    handler: F,
) -> Stateful<Div>
where
    F: Fn(&mut Window, &mut App) + 'static,
{
    crate::ui::components::game_install::action(colors, label.clone(), label, primary)
        .on_click(move |event, window, cx| {
            if event.standard_click() { handler(window, cx); }
        })
}
