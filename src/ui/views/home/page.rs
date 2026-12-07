use crate::core::version::launch_versions::{self, LaunchVersionEntry};
use crate::plugins::events::{
    CompactBehavior, InjectionLayout, InjectionSlot, PluginInjectionRegistration,
};
use crate::ui::animation::{SpringValue, spring_bouncy, spring_snappy};
use crate::ui::components::scroll::ScrollableElement as _;
#[cfg(not(target_os = "android"))]
use crate::ui::hooks::launcher;
use crate::ui::hooks::launcher::LaunchVersionDescriptor;
use crate::ui::hooks::local_versions::{
    LocalVersionsSnapshot, VersionRefresh, channel_label, snapshot,
};
#[cfg(not(target_os = "android"))]
use crate::ui::hooks::local_versions::{icon, use_versions};
#[cfg(not(target_os = "android"))]
use crate::ui::navigation::{AppRoute, set_route};
use crate::ui::state::i18n::I18n;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::{DarkColors, LightColors, lerp_theme_colors};
#[cfg(target_os = "android")]
use crate::ui::views::manage::android_packages as android_versions;
use gpui::AnimationExt as _;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_hooks::{hook_element, hook_render};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

const TITLEBAR_TOP_OFFSET_PX: f32 = 0.0;
const TITLEBAR_HEIGHT_PX: f32 = 60.0;
const TITLEBAR_CLEARANCE_PX: f32 = 12.0;
const HOME_SIDEBAR_DEFAULT_WIDTH_PX: f32 = 304.0;
const HOME_SIDEBAR_MIN_WIDTH_PX: f32 = 248.0;
const HOME_SIDEBAR_MAX_WIDTH_PX: f32 = 328.0;
const HOME_SIDEBAR_DEFAULT_MAX_HEIGHT_PX: f32 = 320.0;

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: impl Into<Hsla>, b: impl Into<Hsla>, t: f32) -> Hsla {
    let a: Hsla = a.into();
    let b: Hsla = b.into();
    Hsla {
        h: lerp_f32(a.h, b.h, t),
        s: lerp_f32(a.s, b.s, t),
        l: lerp_f32(a.l, b.l, t),
        a: lerp_f32(a.a, b.a, t),
    }
}

fn icon_path(path: &'static str) -> Svg {
    svg().path(path)
}

fn kind_label(_i18n: &I18n, kind: &str) -> SharedString {
    match kind.to_ascii_uppercase().as_str() {
        "GDK" => t!("common.gdk"),
        "UWP" => t!("common.uwp"),
        other => SharedString::from(other.to_string()),
    }
}

struct VersionMenuRow {
    id: SharedString,
    label: SharedString,
    version: SharedString,
    name: SharedString,
    icon: crate::ui::hooks::local_versions::LaunchVersionIcon,
    kind: SharedString,
    badge: SharedString,
    #[cfg(target_os = "android")]
    android_id: android_versions::Selection,
}

#[hook_element]
pub(crate) struct HomePageView {
    versions_started: bool,
    versions_loading: bool,
    versions_error: Option<SharedString>,
    versions: Vec<LaunchVersionEntry>,
    applied_versions_revision: Option<u64>,
    version_kind_labels: Vec<SharedString>,
    version_kind_labels_key: Option<(u64, u64)>,
    selected_folder: Option<SharedString>,
    dropdown_open: bool,
    /// 下拉展开进度弹簧：展开 Q 弹、收起干脆，中途切换目标不跳变。
    dropdown_spring: SpringValue,
    dropdown_animating: bool,
    dropdown_motion_from: f32,
    dropdown_motion_generation: u64,
    active: bool,
    _subscriptions: Vec<Subscription>,
}

impl HomePageView {
    fn apply_local_versions_snapshot(&mut self, snapshot: &LocalVersionsSnapshot) {
        if self.applied_versions_revision == Some(snapshot.revision) {
            self.versions_loading = snapshot.loading;
            self.versions_error = snapshot.error.clone();
            if self.versions.is_empty() && !self.versions_loading {
                self.dropdown_open = false;
            }
            return;
        }

        self.applied_versions_revision = Some(snapshot.revision);
        self.version_kind_labels_key = None;
        self.versions_loading = snapshot.loading;
        self.versions_error = snapshot.error.clone();
        self.versions = snapshot.versions.iter().cloned().collect();

        if let Some(selected) = self.selected_folder.clone() {
            let exists = self
                .versions
                .iter()
                .any(|version| version.folder.as_ref() == selected.as_ref());
            if !exists {
                self.selected_folder = self
                    .versions
                    .first()
                    .map(|version| SharedString::from(version.folder.clone()));
            }
        } else {
            self.selected_folder = self
                .versions
                .first()
                .map(|version| SharedString::from(version.folder.clone()));
        }

        if self.versions.is_empty() && !self.versions_loading {
            self.dropdown_open = false;
        }
    }

    pub(crate) fn new(
        prefetched_versions: Option<Vec<LaunchVersionEntry>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let prefetched_seed = prefetched_versions.clone();
        let (versions, selected_folder, versions_started, versions_loading, versions_error) =
            if let Some(mut prefetched_versions) = prefetched_versions {
                launch_versions::sort(&mut prefetched_versions);
                let first = prefetched_versions
                    .first()
                    .map(|version| SharedString::from(version.folder.clone()));
                (prefetched_versions, first, true, false, None)
            } else {
                (Vec::new(), None, false, false, None)
            };

        let subscriptions = vec![
            #[cfg(target_os = "android")]
            cx.observe_global::<android_versions::State>(|this, cx| {
                if this.active {
                    if android_versions::version_count(cx) == 0 {
                        this.dropdown_open = false;
                        this.dropdown_spring.snap_to(0.0);
                        this.dropdown_animating = false;
                        this.dropdown_motion_from = 0.0;
                    }
                    cx.notify();
                }
            }),
            cx.observe_global::<ThemeState>(|this, cx| {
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
            versions_started,
            versions_loading,
            versions_error,
            versions,
            applied_versions_revision: None,
            version_kind_labels: Vec::new(),
            version_kind_labels_key: None,
            selected_folder,
            dropdown_open: false,
            dropdown_spring: SpringValue::new(0.0).with_spring(spring_bouncy()),
            dropdown_animating: false,
            dropdown_motion_from: 0.0,
            dropdown_motion_generation: 0,
            active: false,
            _subscriptions: subscriptions,
            __gpui_hooks: RefCell::new(Vec::new()),
            __gpui_hook_index: Cell::new(0),
            __gpui_hook_count: Cell::new(0),
        };

        if let Some(versions) = prefetched_seed.as_deref() {
            crate::ui::hooks::local_versions::seed(versions, cx);
        }

        let snapshot = snapshot(cx);
        this.apply_local_versions_snapshot(&snapshot);
        this
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }

        self.active = active;
        if !active {
            self.dropdown_open = false;
            self.dropdown_spring.snap_to(0.0);
            self.dropdown_animating = false;
            self.dropdown_motion_from = 0.0;
            return;
        }

        self.ensure_versions_loaded(VersionRefresh::IfNeeded, cx);
        cx.notify();
    }

    fn ensure_versions_loaded(&mut self, refresh: VersionRefresh, cx: &mut Context<Self>) {
        self.versions_started = true;
        #[cfg(not(target_os = "android"))]
        crate::ui::hooks::local_versions::ensure_loaded(refresh, cx);
        #[cfg(target_os = "android")]
        {
            let _ = refresh;
            android_versions::refresh(cx);
        }
    }

    fn refresh_version_kind_labels(&mut self, i18n: &I18n) {
        let key = (
            self.applied_versions_revision.unwrap_or_default(),
            i18n.revision(),
        );
        if self.version_kind_labels_key == Some(key) {
            return;
        }
        self.version_kind_labels = self
            .versions
            .iter()
            .map(|version| kind_label(i18n, version.kind.as_ref()))
            .collect();
        self.version_kind_labels_key = Some(key);
    }

    fn sync_dropdown_animation(&mut self, now: Instant) -> f32 {
        let sample = self.dropdown_spring.sample(now);
        if !self.dropdown_open && sample.value <= 0.01 {
            self.dropdown_spring.snap_to(0.0);
            self.dropdown_animating = false;
            return 0.0;
        }
        self.dropdown_animating = !sample.done;
        sample.value.clamp(0.0, 1.08)
    }

    fn begin_dropdown_transition(&mut self, open: bool) {
        if self.dropdown_open == open {
            return;
        }

        let now = Instant::now();
        self.dropdown_motion_from = self.dropdown_spring.sample(now).value.clamp(0.0, 1.08);
        self.dropdown_motion_generation = self.dropdown_motion_generation.wrapping_add(1);
        self.dropdown_open = open;
        let spring = if open {
            spring_bouncy()
        } else {
            spring_snappy()
        };
        self.dropdown_spring
            .retarget_with_spring(if open { 1.0 } else { 0.0 }, spring, now);
        self.dropdown_animating = true;
    }

    fn render_dropdown(
        &self,
        theme_colors: &crate::ui::theme::ThemeColors,
        accent: Hsla,
        list_bg: Hsla,
        list_border: Hsla,
        desired_list_h_px: f32,
        item_height_px: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Keep the same list element mounted for the entire in-flight spring,
        // including its zero-height first and last samples. Returning a different
        // empty element at an arbitrary epsilon discards retained list identity
        // and can produce a one-frame flash when rapidly reversing direction.
        // Keep the list at its final viewport while the spring changes only the
        // rounded card's height; its rows do not need a new viewport each frame.
        #[cfg(not(target_os = "android"))]
        let version_count = self.versions.len();
        #[cfg(target_os = "android")]
        let version_count = android_versions::version_count(cx);
        let theme_colors = theme_colors.clone();
        let versions = uniform_list(
            "home-version-list-scroll",
            version_count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                range
                    .filter_map(|index| {
                        #[cfg(not(target_os = "android"))]
                        let row = {
                            let version = this.versions.get(index)?;
                            VersionMenuRow {
                                id: version.folder.clone().into(),
                                label: version.folder.clone().into(),
                                version: version.version.clone().into(),
                                name: version.name.clone().into(),
                                icon: icon(
                                    version.custom_icon_path.as_deref(),
                                    version.name.as_ref(),
                                ),
                                kind: version.kind.clone().into(),
                                badge: this.version_kind_labels.get(index)?.clone(),
                            }
                        };
                        #[cfg(target_os = "android")]
                        let row = {
                            let entry = android_versions::version_at(cx, index)?;
                            let icon = entry.icon();
                            VersionMenuRow {
                                id: entry.id.key(),
                                label: entry.name.clone(),
                                name: entry.name,
                                version: entry.version,
                                icon,
                                kind: "Android".into(),
                                badge: entry.caption,
                                android_id: entry.id,
                            }
                        };
                        Some(this.render_dropdown_item(
                            row,
                            &theme_colors,
                            accent,
                            item_height_px,
                            cx,
                        ))
                    })
                    .collect()
            }),
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .with_item_height(px(item_height_px))
        .h_full();
        let from = self.dropdown_motion_from;
        let target = if self.dropdown_open { 1.0 } else { 0.0 };
        let spring = if self.dropdown_open {
            spring_bouncy()
        } else {
            spring_snappy()
        };
        div()
            .w_full()
            .relative()
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .overflow_hidden()
            .bg(if cfg!(target_os = "android") { Hsla { a: 1., ..list_bg } } else { list_bg })
            .border_1()
            .border_color(list_border)
            .when(!cfg!(target_os = "android"), |menu| menu.shadow(vec![BoxShadow {
                color: Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.10,
                },
                blur_radius: px(40.0),
                spread_radius: px(-5.0),
                offset: point(px(0.0), px(20.0)),
            }]))
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .h(px(desired_list_h_px))
                    .p(px(6.0))
                    .child(versions),
            )
            .with_animation(
                SharedString::from(format!(
                    "home-version-list-motion-{}",
                    self.dropdown_motion_generation
                )),
                Animation::spring(spring).fill_mode(FillMode::Both),
                move |card, progress| {
                    let reveal = (from + (target - from) * progress).clamp(0.0, 1.08);
                    card.h(px(desired_list_h_px * reveal))
                        .opacity((reveal / 0.04).min(1.0))
                },
            )
            .into_any_element()
    }

    fn render_dropdown_item(
        &self,
        row: VersionMenuRow,
        theme_colors: &crate::ui::theme::ThemeColors,
        accent: Hsla,
        item_height_px: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(not(target_os = "android"))]
        let selected = self.selected_folder.as_ref() == Some(&row.id);
        #[cfg(target_os = "android")]
        let selected = android_versions::selected(cx) == Some(row.android_id);
        let item_bg = if selected {
            Hsla { a: 0.10, ..accent }
        } else {
            Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: 0.0,
            }
        };
        let hover_bg = Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.5,
            a: 0.12,
        };
        let mut icon_bg: Hsla = rgb(0x808080).into();
        icon_bg.a = 0.10;
        let (kind_bg, kind_fg): (Hsla, Hsla) = if row.kind.eq_ignore_ascii_case("UWP") {
            (
                Hsla {
                    a: 0.15,
                    ..rgb(0x06b6d4).into()
                },
                rgb(0x0891b2).into(),
            )
        } else if row.kind.eq_ignore_ascii_case("GDK") {
            (
                Hsla {
                    a: 0.15,
                    ..rgb(0x8b5cf6).into()
                },
                rgb(0x7c3aed).into(),
            )
        } else {
            (
                Hsla {
                    a: 0.15,
                    ..rgb(0x94a3b8).into()
                },
                rgb(0x64748b).into(),
            )
        };
        let is_preview = row.name.contains("Preview") || row.name.contains("Beta");
        let channel_label = channel_label(cx.global::<I18n>(), row.name.as_ref());
        let channel_color = if is_preview {
            theme_colors.danger
        } else {
            theme_colors.accent
        };

        div()
            .id((ElementId::from("home-version-item"), row.id.clone()))
            .relative()
            .w_full()
            .h(px(item_height_px))
            .px(px(12.0))
            .py(px(10.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .bg(item_bg)
            .hover(move |style| if selected { style } else { style.bg(hover_bg) })
            .active(|style| style.scale(0.97))
            .cursor_pointer()
            .child(
                div()
                    .w(px(40.0))
                    .h(px(40.0))
                    .rounded(px(crate::ui::theme::tokens::radius::SM))
                    .overflow_hidden()
                    .bg(icon_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        img(row.icon)
                            .size_full()
                            .rounded(px(crate::ui::theme::tokens::radius::SM))
                            .object_fit(ObjectFit::Cover),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div().flex().min_w(px(0.)).items_center().child(
                            div()
                                .min_w(px(0.))
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme_colors.text_primary)
                                .truncate()
                                .child(row.label),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(theme_colors.text_secondary)
                                    .child(row.version),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(crate::ui::theme::tokens::radius::XS))
                                    .bg(kind_bg)
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(kind_fg)
                                    .child(row.badge),
                            )
                            .when(!cfg!(target_os = "android"), |row| {
                                row.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(crate::ui::theme::tokens::radius::XS))
                                        .bg(Hsla {
                                            a: 0.14,
                                            ..channel_color
                                        })
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(channel_color)
                                        .child(channel_label),
                                )
                            }),
                    ),
            )
            .when(selected, |style| {
                style.child(
                    svg()
                        .path(lucide_gpui::icon!(circle_check))
                        .size(px(16.0))
                        .text_color(Hsla { a: 0.9, ..accent }),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    #[cfg(not(target_os = "android"))]
                    {
                        this.selected_folder = Some(row.id.clone());
                    }
                    #[cfg(target_os = "android")]
                    android_versions::select(row.android_id, cx);
                    this.begin_dropdown_transition(false);
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn render_launch_primary(
        &self,
        launch_label: SharedString,
        launch_sub: SharedString,
        selected_version: Option<LaunchVersionDescriptor>,
        loading: bool,
        action_icon: &'static str,
        foreground: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("launch-primary")
            .min_w(px(0.))
            .flex_1()
            .h_full()
            .px(px(if cfg!(target_os = "android") { 12. } else { 24. }))
            .relative()
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .min_w(px(0.))
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(if cfg!(target_os = "android") { 0. } else { 2. }))
                    .when(cfg!(target_os = "android"), |text| text.pr(px(24.)))
                    .child(
                        div().flex().items_center().child(
                            div()
                                .when(cfg!(target_os = "android"), |label| label.min_w(px(0.)).truncate())
                                .text_size(px(if cfg!(target_os = "android") { 14. } else { 18. }))
                                .font_weight(FontWeight::BOLD)
                                .text_color(foreground)
                                .child(launch_label),
                        ),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(if cfg!(target_os = "android") { 11. } else { 13. }))
                            .text_color(foreground.opacity(0.85))
                            .child(launch_sub),
                    ),
            )
            .child({
                let icon: AnyElement = if loading {
                    icon_path(lucide_gpui::icon!(loader_circle))
                        .size(px(if cfg!(target_os = "android") { 20. } else { 40. }))
                        .text_color(foreground)
                        .with_visual_animation(
                            "home-launch-loading-spinner",
                            Animation::new(Duration::from_secs(1))
                                .repeat()
                                .with_property(AnimationProperty::rotation(
                                    radians(0.0),
                                    radians(std::f32::consts::TAU),
                                )),
                        )
                        .expect("loading rotation is a renderer visual property")
                        .into_any_element()
                } else {
                    icon_path(action_icon)
                        .size(px(if cfg!(target_os = "android") { 32. } else { 48. }))
                        .text_color(foreground)
                        .into_any_element()
                };
                let opacity = if loading { 0.20 } else { 0.10 };
                div()
                    .absolute()
                    .right(px(10.0))
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .flex()
                    .items_center()
                    .opacity(opacity)
                    .child(icon)
            })
            .hover(|style| {
                style.bg(Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 1.0,
                    a: 0.08,
                })
            })
            .active(|style| style.scale(0.985).opacity(0.9))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, _event, _window, cx| {
                    #[cfg(target_os = "android")]
                    {
                        let _ = &selected_version;
                        android_versions::activate_selection(cx);
                    }
                    #[cfg(not(target_os = "android"))]
                    if let Some(version) = selected_version.clone() {
                        let _ = launcher::start(version, cx);
                    } else {
                        set_route(cx, AppRoute::Download);
                    }

                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn render_launch_secondary(
        &self,
        is_empty: bool,
        dropdown_factor: f32,
        foreground: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chevron: AnyElement = if is_empty {
            icon_path(lucide_gpui::icon!(download))
                .size(px(20.0))
                .text_color(foreground)
                .into_any_element()
        } else {
            icon_path(lucide_gpui::icon!(chevron_down))
                .size(px(16.0))
                .text_color(foreground)
                .with_stable_sampled_animation(
                    "home-version-chevron-motion",
                    AnimationProperty::rotation(radians(0.0), radians(std::f32::consts::PI)),
                    dropdown_factor,
                    false,
                )
                .into_any_element()
        };

        div()
            .id("launch-secondary")
            .flex_none()
            .w(px(if cfg!(target_os = "android") { 44. } else { 60. }))
            .h_full()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| {
                style.bg(Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 1.0,
                    a: 0.12,
                })
            })
            .active(|style| style.opacity(0.9))
            .when(is_empty && cfg!(target_os = "android"), |style| {
                style.on_click(cx.listener(|_this, _event, _window, cx| {
                    cx.open_url(
                        "https://play.google.com/store/apps/details?id=com.mojang.minecraftpe",
                    );
                }))
            })
            .when(!is_empty, |style| {
                style.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.begin_dropdown_transition(!this.dropdown_open);
                        cx.notify();
                    }),
                )
            })
            .child(chevron)
            .into_any_element()
    }

    fn render_home_sidebar(
        &self,
        layout: InjectionLayout,
        theme_colors: &crate::ui::theme::ThemeColors,
        theme_dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let launch_bar_height_px = 72.0;
        let launcher_width_px = 288.0;
        let side_margin_px = 40.0;
        let window_width_px = window.bounds().size.width / px(1.0);
        let window_height_px = window.bounds().size.height / px(1.0);
        let compact = window_width_px < 820.0;
        let requested_width_px = f32::from(
            layout
                .preferred_width
                .unwrap_or(HOME_SIDEBAR_DEFAULT_WIDTH_PX as u16),
        );
        let min_width_px = f32::from(layout.min_width.unwrap_or(HOME_SIDEBAR_MIN_WIDTH_PX as u16))
            .clamp(HOME_SIDEBAR_MIN_WIDTH_PX, HOME_SIDEBAR_MAX_WIDTH_PX);
        let max_width_px = f32::from(layout.max_width.unwrap_or(HOME_SIDEBAR_MAX_WIDTH_PX as u16))
            .clamp(min_width_px, HOME_SIDEBAR_MAX_WIDTH_PX);
        let available_width_px = window_width_px - launcher_width_px - side_margin_px * 3.0;
        let width_px = requested_width_px
            .clamp(min_width_px, max_width_px)
            .min(available_width_px.max(min_width_px));
        let requested_max_height_px = f32::from(
            layout
                .max_height
                .unwrap_or(HOME_SIDEBAR_DEFAULT_MAX_HEIGHT_PX as u16),
        )
        .clamp(180.0, 460.0);
        let top_px = TITLEBAR_TOP_OFFSET_PX
            + TITLEBAR_HEIGHT_PX
            + TITLEBAR_CLEARANCE_PX
            + if compact { 12.0 } else { 18.0 };
        let launch_area_bottom_px =
            side_margin_px + launch_bar_height_px + if compact { 34.0 } else { 28.0 };
        let available_height_px = (window_height_px - top_px - launch_area_bottom_px).max(160.0);
        let max_height_px = requested_max_height_px.min(available_height_px);

        let left_px = if compact {
            side_margin_px.min(24.0)
        } else {
            side_margin_px
        };

        let mut panel_bg = theme_colors.settings_panel_bg;
        panel_bg.a = if theme_dark { 0.70 } else { 0.76 };
        let mut panel_border = theme_colors.border;
        panel_border.a = if theme_dark { 0.28 } else { 0.34 };

        let mut panel = div()
            .id("home-plugin-sidebar")
            .absolute()
            .left(px(left_px))
            .top(px(top_px))
            .w(px(width_px))
            .max_h(px(max_height_px))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(8.0))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .overflow_hidden()
            .border_1()
            .border_color(panel_border)
            .bg(panel_bg)
            .shadow(vec![
                BoxShadow {
                    color: Hsla {
                        h: 0.0,
                        s: 0.0,
                        l: 0.0,
                        a: if theme_dark { 0.20 } else { 0.10 },
                    },
                    blur_radius: px(24.0),
                    spread_radius: px(-12.0),
                    offset: point(px(0.0), px(12.0)),
                },
                BoxShadow {
                    color: Hsla {
                        a: 0.10,
                        ..theme_colors.accent
                    },
                    blur_radius: px(20.0),
                    spread_radius: px(-18.0),
                    offset: point(px(0.0), px(6.0)),
                },
            ]);

        if matches!(layout.compact_behavior, CompactBehavior::Scroll) {
            panel = panel.overflow_y_scrollbar().scrollbar_width(px(0.0));
        }

        let injections =
            crate::plugins::runtime::render_injections(cx, InjectionSlot::HomeSidebar, Some("/"));
        for injection in injections {
            panel = panel.child(
                crate::ui::views::plugin::elements::render_validated_view_tree(
                    &injection.tree,
                    &injection.plugin_id,
                    Some("/"),
                    window,
                    cx,
                ),
            );
        }

        panel.into_any_element()
    }
}

fn merged_home_sidebar_layout(registrations: &[PluginInjectionRegistration]) -> InjectionLayout {
    let mut result = InjectionLayout::default();
    let mut found = false;
    for registration in registrations {
        let layout = registration.layout.unwrap_or_default();
        if !found || layout.priority >= result.priority {
            result = layout;
            found = true;
        }
    }
    result
}

#[hook_render]
impl Render for HomePageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(not(target_os = "android"))]
        {
            let local_versions = use_versions(self, cx);
            self.apply_local_versions_snapshot(&local_versions);
        }

        if !self.active {
            return div().into_any_element();
        }

        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let theme_k = theme.factor(now);
        let theme_dark = theme.target_dark;
        let theme_colors = lerp_theme_colors(
            &LightColors::theme(),
            &DarkColors::theme(),
            theme_k,
            theme.accent,
        );
        let dropdown_factor = self.sync_dropdown_animation(now);
        let dropdown_visible = self.dropdown_open || self.dropdown_animating;
        #[cfg(not(target_os = "android"))]
        let i18n = cx.global::<I18n>();

        #[cfg(not(target_os = "android"))]
        let (version_count, loading) = (self.versions.len(), self.versions_loading);
        #[cfg(target_os = "android")]
        let (version_count, loading) = (
            android_versions::version_count(cx),
            android_versions::loading(cx),
        );
        let initial_versions_loading = loading && version_count == 0;
        let is_empty = version_count == 0 && !initial_versions_loading;
        #[cfg(not(target_os = "android"))]
        let selected_version = self.selected_folder.as_ref().and_then(|folder| {
            self.versions
                .iter()
                .find(|version| version.folder.as_ref() == folder.as_ref())
        });
        #[cfg(not(target_os = "android"))]
        let selected_launch_version = selected_version.map(|version| LaunchVersionDescriptor {
            folder: version.folder.clone().into(),
            name: version.name.clone().into(),
            version: version.version.clone().into(),
            kind: version.kind.clone().into(),
            path: version.path.clone().into(),
            launch_args: None,
        });
        #[cfg(not(target_os = "android"))]
        let launch_label = if initial_versions_loading {
            t!("common.loading")
        } else if is_empty {
            t!("common.no_installed")
        } else {
            t!("Sidebar.launch")
        };
        #[cfg(not(target_os = "android"))]
        let launch_sub = if initial_versions_loading {
            t!("common.loading")
        } else if is_empty {
            t!("common.go_download")
        } else if let Some(version) = selected_version {
            version.version.clone().into()
        } else {
            t!("common.all_versions")
        };
        #[cfg(target_os = "android")]
        let selected_launch_version = None;
        #[cfg(target_os = "android")]
        let selected =
            android_versions::selected(cx).and_then(|id| android_versions::version(cx, id));
        #[cfg(target_os = "android")]
        let launch_label = if initial_versions_loading {
            t!("common.loading")
        } else if selected
            .as_ref()
            .is_some_and(|r| !r.can_launch)
        {
            t!("Sidebar.versions")
        } else if is_empty {
            t!("common.no_installed")
        } else {
            t!("Android.open_minecraft")
        };
        #[cfg(target_os = "android")]
        let launch_sub = selected
            .as_ref()
            .map(|row| {
                if matches!(row.id, android_versions::Selection::Installed) {
                    if row.can_launch {
                        row.version.clone()
                    } else {
                        t!("Android.launch_signer_mismatch")
                    }
                } else {
                    row.name.clone()
                }
            })
            .unwrap_or_else(|| t!("Android.get_minecraft"));
        #[cfg(not(target_os = "android"))]
        if dropdown_visible {
            self.refresh_version_kind_labels(i18n);
        }

        let accent = theme_colors.accent;
        let launch_bg = Hsla { a: 1.0, ..accent };
        // Match the desktop launch action's paired theme stops and white content.
        let launch_foreground: Hsla = rgb(0xffffff).into();
        let launch_gradient = linear_gradient(
            135.0,
            linear_color_stop(launch_bg, 0.0),
            linear_color_stop(theme_colors.accent_hover, 1.0),
        );
        let divider = launch_foreground.opacity(0.15);
        let mut glass_bg_light: Hsla = rgb(0xffffff).into();
        glass_bg_light.a = 0.85;
        let mut glass_bg_dark: Hsla = rgb(0x0f172a).into();
        glass_bg_dark.a = 0.85;
        let list_bg = lerp_color(glass_bg_light, glass_bg_dark, theme_k);
        let mut list_border: Hsla = rgb(0xffffff).into();
        list_border.a = 0.10;
        let android = cfg!(target_os = "android");
        #[cfg(target_os = "android")]
        let extent = crate::android::content_size(window.viewport_size());
        #[cfg(not(target_os = "android"))]
        let extent = window.bounds().size;
        let window_width_px = extent.width / px(1.);
        let window_height_px = extent.height / px(1.);
        let launch_bar_height_px = if android { (window_height_px * 0.14).clamp(44., 58.) } else { 72. };
        let launch_bar_gap_px = if android { (window_height_px * 0.015).clamp(4., 8.) } else { 10. };
        let launch_bar_bottom_margin_px = if android { (window_height_px * 0.012).clamp(3., 7.) } else { 40. };
        let launch_bar_right_margin_px = if android { (window_width_px * 0.012).clamp(7., 14.) } else { 40. };
        let launcher_width_px = if android {
            (window_width_px * 0.34).clamp(200., 280.)
                .min((window_width_px - launch_bar_right_margin_px * 2.).max(0.))
        } else { 288. };
        let titlebar_reserved_height_px = if android {
            crate::ui::components::page_shell::chrome_height() / px(1.) + 10.
        } else {
            TITLEBAR_TOP_OFFSET_PX + TITLEBAR_HEIGHT_PX + TITLEBAR_CLEARANCE_PX
        };
        let available_list_h_px = (window_height_px
            - titlebar_reserved_height_px
            - launch_bar_bottom_margin_px
            - launch_bar_height_px
            - launch_bar_gap_px)
            .max(0.0);
        let item_height_px = 60.0;
        let list_padding_px = 12.0;
        let desired_list_h_px =
            (version_count as f32 * item_height_px + list_padding_px).min(available_list_h_px);

        let mut launcher_root = div()
            .absolute()
            .right(px(launch_bar_right_margin_px))
            .bottom(px(launch_bar_bottom_margin_px))
            .w(px(launcher_width_px))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(launch_bar_gap_px));

        if !self.versions_loading
            && !self.dropdown_open
            && let Some(message) = self.versions_error.clone()
        {
            launcher_root = launcher_root.child(
                div()
                    .w_full()
                    .rounded(px(crate::ui::theme::tokens::radius::MD))
                    .bg(lerp_color(
                        Hsla {
                            a: 0.12,
                            ..theme_colors.danger
                        },
                        Hsla {
                            a: 0.18,
                            ..theme_colors.danger
                        },
                        theme_k,
                    ))
                    .border_1()
                    .border_color(Hsla {
                        a: 0.45,
                        ..theme_colors.danger
                    })
                    .p(px(10.0))
                    .text_size(px(11.0))
                    .text_color(theme_colors.text_primary)
                    .whitespace_normal()
                    .child(message),
            );
        }

        let launch_bar = div()
            .w_full()
            .h(px(launch_bar_height_px))
            .rounded(px(if android { crate::ui::theme::tokens::radius::SM } else { crate::ui::theme::tokens::radius::XL }))
            .overflow_hidden()
            .when(android, |button| {
                // Keep an opaque backing if the gradient quad is absent during a transition.
                button.bg(launch_bg).child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(crate::ui::theme::tokens::radius::SM))
                        .bg(launch_gradient.clone()),
                )
            })
            .when(!android, |button| button.bg(launch_gradient))
            .child(div().absolute().inset_0())
            .when(!android, |button| button.shadow(vec![
                BoxShadow {
                    color: Hsla {
                        a: 0.30,
                        ..launch_bg
                    },
                    blur_radius: px(24.0),
                    spread_radius: px(-8.0),
                    offset: point(px(0.0), px(10.0)),
                },
                BoxShadow {
                    color: Hsla {
                        a: 0.10,
                        ..rgb(0x000000).into()
                    },
                    blur_radius: px(6.0),
                    spread_radius: px(-2.0),
                    offset: point(px(0.0), px(2.0)),
                },
            ]))
            .child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .child(self.render_launch_primary(
                        launch_label,
                        launch_sub.clone(),
                        selected_launch_version,
                        initial_versions_loading,
                        if is_empty {
                            lucide_gpui::icon!(download)
                        } else {
                            #[cfg(target_os = "android")]
                            if selected.as_ref().is_some_and(|entry| !entry.can_launch) {
                                lucide_gpui::icon!(list)
                            } else {
                                lucide_gpui::icon!(play)
                            }
                            #[cfg(not(target_os = "android"))]
                            lucide_gpui::icon!(play)
                        },
                        launch_foreground,
                        cx,
                    ))
                    .child(div().w(px(1.0)).h_full().bg(divider))
                    .child(self.render_launch_secondary(is_empty, dropdown_factor, launch_foreground, cx)),
            );
        let launch_bar: AnyElement = if initial_versions_loading {
            launch_bar
                .with_visual_animation(
                    "home-launch-loading-pulse",
                    Animation::new(Duration::from_secs_f32(4.0 / 3.0))
                        .repeat()
                        .with_easing(|t| {
                            (0.5 + 0.5 * (std::f32::consts::TAU * t).sin()).clamp(0.0, 1.0)
                        })
                        .with_property(AnimationProperty::opacity(0.6, 1.0)),
                )
                .expect("animation declares presentation properties")
                .into_any_element()
        } else {
            launch_bar.into_any_element()
        };

        if !is_empty && dropdown_visible {
            launcher_root = launcher_root.child(self.render_dropdown(
                &theme_colors,
                accent,
                list_bg,
                list_border,
                desired_list_h_px,
                item_height_px,
                cx,
            ));
        }

        launcher_root = launcher_root.child(launch_bar);

        let mut overlay = div().absolute().inset_0().child(launcher_root);
        let sidebar_registrations = crate::plugins::runtime::injection_registrations(
            cx,
            InjectionSlot::HomeSidebar,
            Some("/"),
        );
        if !sidebar_registrations.is_empty() {
            overlay = overlay.child(self.render_home_sidebar(
                merged_home_sidebar_layout(&sidebar_registrations),
                &theme_colors,
                theme_dark,
                window,
                cx,
            ));
        }

        overlay.into_any_element()
    }
}
