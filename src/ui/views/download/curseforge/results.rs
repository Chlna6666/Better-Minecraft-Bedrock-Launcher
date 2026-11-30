use super::*;
use gpui::{BoundedImageCache, BoundedImageCacheConfig, Task};
use std::collections::HashSet;

pub(super) const RESULT_LOGO_BYTES_PER_ITEM: usize = 384 * 1024;

pub(crate) struct ResultsListView {
    pub(crate) _subscriptions: Vec<Subscription>,
    pub(crate) cached_page_card_props: Rc<[ResultCardProps]>,
    pub(crate) result_logo_cache: Entity<BoundedImageCache>,
    pub(crate) result_image_prefetch_task: Option<Task<anyhow::Result<()>>>,
    pub(crate) result_image_notify_task: Option<Task<anyhow::Result<()>>>,
    pub(crate) result_logo_reveal_task: Option<Task<anyhow::Result<()>>>,
    pub(crate) visible_revealed_logo_urls: HashSet<SharedString>,
    pub(crate) last_observed_tab: DownloadTab,
    active: bool,
    pub(crate) last_observed_view_epoch: u64,
    last_observed_list_seq: u64,
    pub(crate) last_observed_page_index: usize,
    pub(crate) last_observed_mod_count: usize,
    pub(crate) last_observed_results_loading: bool,
    pub(crate) last_observed_visible_slice_start: usize,
    pub(crate) last_observed_visible_slice_len: usize,
    pub(crate) last_observed_result_image_change_seq: u64,
    pub(crate) last_prepared_results_signature: (u64, usize, usize, usize, usize),
    pub(crate) last_image_work_signature: (u64, usize, usize, usize, bool, bool, bool, usize),
    pub(crate) last_image_prefetch_signature: (u64, usize, usize, usize, bool, bool, bool, usize),
}

impl ResultsListView {
    fn release_cached_result_cards(&mut self) {
        self.cached_page_card_props = Rc::from([]);
        self.result_image_prefetch_task.take();
        self.result_image_notify_task.take();
        self.result_logo_reveal_task.take();
        self.visible_revealed_logo_urls.clear();
        self.last_observed_page_index = usize::MAX;
        self.last_observed_mod_count = 0;
        self.last_observed_results_loading = false;
        self.last_observed_visible_slice_start = usize::MAX;
        self.last_observed_visible_slice_len = 0;
        self.last_prepared_results_signature = (u64::MAX, usize::MAX, 0, usize::MAX, 0);
        self.last_image_work_signature = (u64::MAX, usize::MAX, usize::MAX, 0, true, true, true, 0);
        self.last_image_prefetch_signature =
            (u64::MAX, usize::MAX, usize::MAX, 0, true, true, true, 0);
    }

    pub(crate) fn sync_visible_result_logo_reveal(&mut self, cx: &mut Context<Self>) {
        let had_visible_reveals = !self.visible_revealed_logo_urls.is_empty();
        self.result_logo_reveal_task.take();
        self.visible_revealed_logo_urls.clear();
        if had_visible_reveals {
            cx.notify();
        }
    }

    pub(crate) fn sync_result_images(&mut self, cx: &mut Context<Self>) {
        let image_work_signature = cx.read_global(|state: &DownloadPageState, _cx| {
            (
                state.curseforge_results_epoch,
                state.curseforge_page_index,
                0,
                state.curseforge_mods.len(),
                state.curseforge_results_loading,
                state.curseforge_pending_page_index.is_some(),
                state.curseforge_disable_result_logos,
                state.curseforge_mods.len(),
            )
        });

        if self.last_image_work_signature == image_work_signature {
            return;
        }

        self.last_image_work_signature = image_work_signature;
        self.result_image_prefetch_task.take();
        self.last_image_prefetch_signature = image_work_signature;
    }

    fn schedule_image_refresh_notify(&mut self, cx: &mut Context<Self>) {
        self.result_image_notify_task.take();
        cx.notify();
    }

    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let (
            last_observed_tab,
            last_observed_view_epoch,
            last_observed_list_seq,
            last_observed_page_index,
            last_observed_mod_count,
            last_observed_results_loading,
            last_observed_visible_slice_start,
            last_observed_visible_slice_len,
        ) = cx.read_global(|state: &DownloadPageState, _cx| {
            (
                state.tab,
                state.curseforge_view_epoch,
                state.curseforge_results_list_seq,
                state.curseforge_page_index,
                state.curseforge_mods.len(),
                state.curseforge_results_loading,
                0,
                state.curseforge_mods.len(),
            )
        });
        let last_observed_result_image_change_seq = 0;

        let subscriptions = vec![
            cx.observe_global::<DownloadPageState>(|this, cx| {
                if !this.active {
                    return;
                }
                let (current_tab, current_view_epoch, list_seq) =
                    cx.read_global(|state: &DownloadPageState, _cx| {
                        (state.tab, state.curseforge_view_epoch, state.curseforge_results_list_seq)
                    });
                let list_changed = this.last_observed_list_seq != list_seq;
                this.last_observed_list_seq = list_seq;

                if current_view_epoch != this.last_observed_view_epoch {
                    this.release_cached_result_cards();
                    this.last_observed_view_epoch = current_view_epoch;
                }

                if current_tab != this.last_observed_tab {
                    this.last_observed_tab = current_tab;
                    if current_tab == DownloadTab::ResourcePack {
                        this.sync_result_images(cx);
                        cx.notify();
                    }
                }

                let (page_index, mod_count, results_loading, visible_slice_start, visible_slice_len) = cx
                    .read_global(|state: &DownloadPageState, _cx| {
                        (
                            state.curseforge_page_index,
                            state.curseforge_mods.len(),
                            state.curseforge_results_loading,
                            0,
                            state.curseforge_mods.len(),
                        )
                    });

                if current_tab == DownloadTab::ResourcePack
                    && (list_changed || page_index != this.last_observed_page_index
                        || mod_count != this.last_observed_mod_count
                        || results_loading != this.last_observed_results_loading
                        || visible_slice_start != this.last_observed_visible_slice_start
                        || visible_slice_len != this.last_observed_visible_slice_len)
                {
                    let previous_page_index = this.last_observed_page_index;
                    let previous_mod_count = this.last_observed_mod_count;
                    let previous_results_loading = this.last_observed_results_loading;
                    let previous_visible_slice_start = this.last_observed_visible_slice_start;
                    let previous_visible_slice_len = this.last_observed_visible_slice_len;

                    this.last_observed_page_index = page_index;
                    this.last_observed_mod_count = mod_count;
                    this.last_observed_results_loading = results_loading;
                    this.last_observed_visible_slice_start = visible_slice_start;
                    this.last_observed_visible_slice_len = visible_slice_len;

                    tracing::debug!(
                        "curseforge results window update: page_index={} mod_count={} results_loading={} visible_slice_start={} visible_slice_len={}",
                        page_index,
                        mod_count,
                        results_loading,
                        visible_slice_start,
                        visible_slice_len
                    );

                    let _ = cx.update_global(|state: &mut DownloadPageState, _cx| {
                        clamp_results_scroll(state)
                    });

                    let scroll_driven_only = current_tab == DownloadTab::ResourcePack
                        && page_index == previous_page_index
                        && mod_count == previous_mod_count
                        && results_loading == previous_results_loading
                        && (visible_slice_start != previous_visible_slice_start
                            || visible_slice_len != previous_visible_slice_len);

                    if scroll_driven_only {
                        this.sync_result_images(cx);
                        this.sync_visible_result_logo_reveal(cx);
                    } else {
                        this.sync_result_images(cx);
                        this.sync_visible_result_logo_reveal(cx);
                    }
                    cx.notify();
                } else if current_tab != DownloadTab::ResourcePack {
                    this.sync_result_images(cx);
                    this.sync_visible_result_logo_reveal(cx);
                }
            }),
            cx.observe_global::<crate::ui::state::theme::ThemeState>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
            cx.observe_global::<I18n>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
        ];

        let mut this = Self {
            _subscriptions: subscriptions,
            cached_page_card_props: Rc::from([]),
            result_logo_cache: BoundedImageCache::new(BoundedImageCacheConfig {
                max_items: RESULT_LOGO_CACHE_ITEMS,
                max_bytes: RESULT_LOGO_CACHE_ITEMS * RESULT_LOGO_BYTES_PER_ITEM,
            }, cx),
            result_image_prefetch_task: None,
            result_image_notify_task: None,
            result_logo_reveal_task: None,
            visible_revealed_logo_urls: HashSet::new(),
            last_observed_tab,
            active: false,
            last_observed_view_epoch,
            last_observed_list_seq,
            last_observed_page_index,
            last_observed_mod_count,
            last_observed_results_loading,
            last_observed_visible_slice_start,
            last_observed_visible_slice_len,
            last_observed_result_image_change_seq,
            last_prepared_results_signature: (u64::MAX, usize::MAX, 0, usize::MAX, 0),
            last_image_work_signature: (u64::MAX, usize::MAX, usize::MAX, 0, true, true, true, 0),
            last_image_prefetch_signature: (
                u64::MAX,
                usize::MAX,
                usize::MAX,
                0,
                true,
                true,
                true,
                0,
            ),
        };
        this.sync_result_images(cx);
        this.sync_visible_result_logo_reveal(cx);
        this
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            let (tab, epoch, page, count, loading) =
                cx.read_global(|state: &DownloadPageState, _| {
                    (
                        state.tab,
                        state.curseforge_view_epoch,
                        state.curseforge_page_index,
                        state.curseforge_mods.len(),
                        state.curseforge_results_loading,
                    )
                });
            if self.last_observed_view_epoch != epoch {
                self.release_cached_result_cards();
            }
            self.last_observed_tab = tab;
            self.last_observed_view_epoch = epoch;
            self.last_observed_list_seq = cx.global::<DownloadPageState>().curseforge_results_list_seq;
            self.last_observed_page_index = page;
            self.last_observed_mod_count = count;
            self.last_observed_results_loading = loading;
            self.last_observed_visible_slice_start = 0;
            self.last_observed_visible_slice_len = count;
            self.sync_result_images(cx);
            cx.notify();
        }
    }
}

impl Render for ResultsListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme = cx.global::<crate::ui::state::theme::ThemeState>();
        let colors = crate::ui::theme::lerp_theme_colors(
            &crate::ui::theme::LightColors::theme(),
            &crate::ui::theme::DarkColors::theme(),
            theme.factor(now),
            theme.accent,
        );
        render_results_list(self, &colors, window, cx)
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct ResultCardProps {
    pub(crate) mod_id: i32,
    pub(crate) title: SharedString,
    pub(crate) summary: SharedString,
    pub(crate) authors: SharedString,
    pub(crate) primary_tag_label: Option<SharedString>,
    pub(crate) logo_url: Option<SharedString>,
    pub(crate) download_count_label: SharedString,
    pub(crate) date_modified_label: SharedString,
}

pub(crate) fn render_result_logo_placeholder(colors: ThemeColors) -> AnyElement {
    div()
        .w(px(42.))
        .h(px(42.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(Hsla {
            a: 0.10,
            ..colors.surface
        })
        .flex()
        .items_center()
        .justify_center()
        .child(themed_icon(
            lucide_gpui::icon!(image),
            16.0,
            colors.text_muted,
        ))
        .into_any_element()
}

fn skeleton_row(colors: &ThemeColors, row: usize) -> Div {
    use crate::ui::theme::tokens::radius;
    use crate::ui::views::download::loading::{skeleton_text, static_block};

    let bar = |width, height| {
        static_block(px(width), px(height), px(radius::FULL), colors.text_secondary, 0.10)
    };
    div()
        .w_full()
        .h(px(super::RESULT_CARD_PITCH_PX))
        .flex_none()
        .child(
            div()
                .w_full()
                .h(px(super::RESULT_CARD_PITCH_PX - 6.))
                .flex_none()
                .rounded(px(radius::MD))
                .px(px(12.))
                .py(px(9.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(static_block(
                    px(42.), px(42.), px(radius::SM), colors.text_secondary, 0.10,
                ).flex_none())
                .child(skeleton_text(
                    SharedString::from(format!("curseforge-loading-text-{row}")),
                    div().flex_1().min_w(px(0.)).overflow_hidden()
                        .flex().flex_col().gap(px(4.))
                        .child(bar(220., 13.))
                        .child(bar(360., 11.))
                        .child(div().flex().gap(px(10.)).items_center().overflow_hidden()
                            .child(bar(120., 10.)).child(bar(80., 10.))
                            .child(bar(72., 10.)).child(bar(64., 10.))),
                ))
                .child(static_block(
                    px(92.), px(30.), px(radius::SM), colors.accent, 0.10,
                ).flex_none()),
        )
}

pub(crate) fn render_aligned_placeholder(
    colors: &ThemeColors,
    state: &DownloadPageState,
    window_height: Pixels,
) -> Div {
    let skeleton_count = crate::ui::views::download::loading::skeleton_count(
        window_height,
        super::RESULT_CARD_PITCH_PX,
        state.curseforge_page_size.max(1) as usize,
    );

    div()
        .size_full()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .px(px(12.))
        .py(px(12.))
        .flex()
        .flex_col()
        .children((0..skeleton_count).map(|row| skeleton_row(colors, row).into_any_element()))
}
