use super::*;
use crate::ui::components::{dialog, icon::themed_icon, tooltip::Tooltip};
use std::path::PathBuf;

impl ManagePageView {
    pub(super) fn open_screenshots_directory(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.game_root.clone() else {
            toast::error(cx, t!("ManagePage.screenshot_directory_missing"));
            return;
        };
        let user = cx.global::<ManagePageState>().selected_gdk_user.clone();
        cx.spawn(async move |_, cx| {
            let lookup = gpui_tokio::Tokio::spawn_result(cx, async move {
                let directory = crate::tasks::runtime::blocking::run_io(move || {
                    root.scan_dirs(
                        crate::core::minecraft::paths::GameTargetDir::Screenshots,
                        user.as_deref(),
                    )
                    .into_iter()
                    .find(|path| path.is_dir())
                })
                .await
                .map_err(anyhow::Error::msg)?;
                Ok::<_, anyhow::Error>(directory)
            })
            .await;
            match lookup {
                Ok(Some(path)) => {
                    if let Err(error) =
                        crate::utils::open_path::open(path.to_string_lossy().into_owned()).await
                    {
                        let _ = cx.update(|cx| toast::error(cx, SharedString::from(error)));
                    }
                }
                Ok(None) => {
                    let _ = cx.update(|cx| {
                        toast::error(cx, t!("ManagePage.screenshot_directory_missing"))
                    });
                }
                Err(error) => {
                    let _ = cx.update(|cx| toast::error(cx, SharedString::from(error.to_string())));
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
}

const GRID_GAP: f32 = 18.;
const CARD_MIN_WIDTH: f32 = 265.;
const THUMB_HEIGHT: f32 = 170.;
const CAPTION_HEIGHT: f32 = 76.;
const CARD_HEIGHT: f32 = THUMB_HEIGHT + CAPTION_HEIGHT + 2.;
const ROW_PITCH: f32 = CARD_HEIGHT + GRID_GAP;

fn grid_geometry(width: f32) -> (usize, f32) {
    let columns = (((width + GRID_GAP) / (CARD_MIN_WIDTH + GRID_GAP)).floor() as usize).clamp(1, 3);
    let card_width = ((width - GRID_GAP * (columns - 1) as f32) / columns as f32).max(1.);
    (columns, card_width)
}

#[derive(Clone)]
struct ScreenshotGallery {
    entries: Arc<[ManageScreenshotEntry]>,
    visible: Rc<[usize]>,
}

impl ScreenshotGallery {
    fn entry(&self, index: usize) -> Option<&ManageScreenshotEntry> {
        self.entries.get(*self.visible.get(index)?)
    }
}

pub(super) struct ScreenshotPreview {
    gallery: ScreenshotGallery,
    index: usize,
    dismiss: modal::DismissHandle,
}

fn step_photo(index: usize, count: usize, next: bool) -> Option<usize> {
    if index >= count {
        return None;
    }
    Some(if next {
        (index + 1) % count
    } else if index == 0 {
        count - 1
    } else {
        index - 1
    })
}

fn open_preview(
    view: &mut ManagePageView,
    gallery: &ScreenshotGallery,
    index: usize,
    cx: &mut Context<ManagePageView>,
) {
    if gallery.entry(index).is_some() {
        view.screenshot_preview = Some(ScreenshotPreview {
            gallery: gallery.clone(),
            index,
            dismiss: modal::DismissHandle::new(),
        });
        cx.notify();
    }
}

fn move_preview(view: &WeakEntity<ManagePageView>, next: bool, cx: &mut App) {
    let _ = view.update(cx, |view, cx| {
        let Some(photo) = view.screenshot_preview.as_mut() else {
            return;
        };
        if let Some(index) = step_photo(photo.index, photo.gallery.visible.len(), next)
            && index != photo.index
        {
            photo.index = index;
            cx.notify();
        }
    });
}

pub(super) fn render_screenshot_preview(
    photo: &ScreenshotPreview,
    colors: &ThemeColors,
    view: WeakEntity<ManagePageView>,
) -> AnyElement {
    let Some(image) = photo.gallery.entry(photo.index).cloned() else {
        return Empty.into_any_element();
    };
    let close = photo.dismiss.clone();
    let cleanup = view.clone();
    let keys = view.clone();
    modal::dismissible_layer(
        PhotoDialog {
            colors: *colors,
            image,
            index: photo.index,
            count: photo.gallery.visible.len(),
            close: close.clone(),
            view,
        },
        colors.backdrop,
        Rc::new(move |cx| {
            let _ = cleanup.update(cx, |view, cx| {
                view.screenshot_preview = None;
                cx.notify();
            });
        }),
        modal::DismissOptions::default()
            .right_sheet(px(530.))
            .on_sheet_key(Rc::new(move |key, cx| {
                if key.modifiers.modified() {
                    return false;
                }
                match key.key.as_str() {
                    "left" => move_preview(&keys, false, cx),
                    "right" => move_preview(&keys, true, cx),
                    _ => return false,
                }
                true
            }))
            .with_handle(close),
    )
}

#[derive(IntoElement)]
struct PhotoDialog {
    colors: ThemeColors,
    image: ManageScreenshotEntry,
    index: usize,
    count: usize,
    close: modal::DismissHandle,
    view: WeakEntity<ManagePageView>,
}

impl RenderOnce for PhotoDialog {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self {
            colors,
            image,
            index,
            count,
            close,
            view,
        } = self;
        let next = view.clone();
        let previous = view.clone();
        let fallback_theme = colors;
        let fallback_label = t!("Import.preview_unavailable");
        let image_height = (window.viewport_size().height * 0.49).clamp(px(120.), px(550.));

        v_stack()
            .id("manage-screenshot-preview")
            .size_full()
            .min_h(px(0.))
            .min_w(px(0.))
            .rounded_l(px(22.))
            .bg(colors.paper)
            .shadow(vec![BoxShadow {
                color: rgba(0x121b2933).into(),
                blur_radius: px(65.),
                spread_radius: px(0.),
                offset: point(px(0.), px(18.)),
            }])
            .overflow_hidden()
            .child(dialog::title_bar(&colors, image.file_name, move |cx| {
                close.dismiss(cx)
            }))
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.))
                    .px(px(24.))
                    .pt(px(6.))
                    .pb(px(18.))
                    .child(
                        div()
                            .w_full()
                            .h(image_height)
                            .rounded(px(14.))
                            .overflow_hidden()
                            .bg(colors.surface)
                            .child(
                                img(PathBuf::from(image.image_path.as_ref()))
                                    .size_full()
                                    .object_fit(ObjectFit::Contain)
                                    .render_to_bounds()
                                    .with_fallback(move || {
                                        center()
                                            .size_full()
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .text_color(fallback_theme.text_secondary)
                                                    .child(fallback_label.clone()),
                                            )
                                            .into_any_element()
                                    }),
                            ),
                    ),
            )
            .child(
                h_stack()
                    .px(px(24.))
                    .py(px(12.))
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(colors.text_secondary)
                            .child(format!("{} / {count}", index + 1)),
                    )
                    .when(count > 1, |footer| {
                        footer
                            .child(
                                flat_action(&colors, "screenshot-previous", false)
                                    .child(t!("ManagePage.previous_screenshot"))
                                    .on_click(move |_, _, cx| move_preview(&previous, false, cx)),
                            )
                            .child(
                                flat_action(&colors, "screenshot-next", false)
                                    .child(t!("ManagePage.next_screenshot"))
                                    .on_click(move |_, _, cx| move_preview(&next, true, cx)),
                            )
                    }),
            )
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ScreenshotListSignature {
    pub(super) screenshots_layout_revision: u64,
    pub(super) screenshots_len: usize,
    pub(super) selected_gdk_user: Option<SharedString>,
    pub(super) query: SharedString,
}

#[derive(Default)]
pub(super) struct ScreenshotListRenderCache {
    pub(super) signature: Option<ScreenshotListSignature>,
    filtered_indices: Rc<[usize]>,
}

impl ManagePageView {
    pub(super) fn refresh_screenshots(&mut self, cx: &mut Context<Self>) {
        self.refresh_snapshot(snapshots::Kind::Screenshot, cx);
    }
    pub(super) fn request_delete_selected_screenshots(&mut self, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        if state.tab != ManageTab::Screenshot
            || !state.asset_selection_mode
            || state.screenshots_loading
        {
            return;
        }
        let Some(instance) = state.selected().map(|entry| entry.path.clone()) else {
            return;
        };
        let mut entries = state
            .selected_asset_keys
            .iter()
            .filter_map(|key| resolve_screenshot_by_key(state, key))
            .collect::<Vec<_>>();
        entries.sort_unstable_by(|a, b| a.image_path.cmp(&b.image_path));
        entries.dedup_by(|a, b| a.image_path == b.image_path);
        if entries.is_empty() {
            return;
        }
        let count = entries.len().to_string();
        self.confirm_dialog = Some(ConfirmDialogState {
            title: t!("AssetManager.delete_title_bulk"),
            description: t!("AssetManager.delete_confirm", count = &count),
            confirm_label: t!("AssetManager.delete_with_count", count = &count),
            danger: true,
            pending: false,
            action: ConfirmAction::DeleteScreenshots {
                instance,
                user: state.selected_gdk_user.clone(),
                entries,
            },
        });
        cx.notify();
    }

    pub(super) fn request_delete_screenshot(
        &mut self,
        entry: ManageScreenshotEntry,
        cx: &mut Context<Self>,
    ) {
        let _i18n = cx.global::<I18n>().clone();
        self.confirm_dialog = Some(ConfirmDialogState {
            title: t!("ManagePage.delete_screenshot_title"),
            description: t!(
                "ManagePage.delete_screenshot_confirm",
                file = &entry.file_name
            ),
            confirm_label: t!("ManagePage.delete_screenshot_title"),
            danger: true,
            pending: false,
            action: ConfirmAction::DeleteScreenshot { entry },
        });
        cx.notify();
    }
}

impl ScreenshotListSignature {
    pub(super) fn from_state(state: &ManagePageState) -> Self {
        Self {
            screenshots_layout_revision: state.screenshots_layout_revision,
            screenshots_len: state.screenshots.len(),
            selected_gdk_user: state.selected_gdk_user.clone(),
            query: SharedString::from(state.screenshot_search_query.trim().to_string()),
        }
    }
}

impl ScreenshotListRenderCache {
    pub(super) fn clear(&mut self) {
        self.signature = None;
        self.filtered_indices = Rc::from([]);
    }

    pub(super) fn refresh(&mut self, state: &ManagePageState) -> bool {
        let signature = ScreenshotListSignature::from_state(state);
        if self.signature.as_ref() == Some(&signature) {
            return false;
        }
        self.filtered_indices = build_filtered_screenshot_indices(state, &signature).into();
        self.signature = Some(signature);
        true
    }

    pub(super) fn filtered_indices(&self) -> Rc<[usize]> {
        Rc::clone(&self.filtered_indices)
    }
}

pub(super) fn build_filtered_screenshot_indices(
    state: &ManagePageState,
    signature: &ScreenshotListSignature,
) -> Vec<usize> {
    let query = signature.query.as_ref();
    let mut indices = Vec::with_capacity(state.screenshots.len());
    for (index, screenshot) in state.screenshots.iter().enumerate() {
        if query.is_empty()
            || text_contains_query(&screenshot.file_name, &query)
            || screenshot
                .capture_time_label
                .as_ref()
                .is_some_and(|label| text_contains_query(label, &query))
            || screenshot
                .gdk_user
                .as_ref()
                .is_some_and(|user| text_contains_query(user, &query))
        {
            indices.push(index);
        }
    }
    indices.sort_by(|left, right| {
        let left = &state.screenshots[*left];
        let right = &state.screenshots[*right];
        right
            .capture_time_iso
            .as_ref()
            .or(right.modified_iso.as_ref())
            .map(SharedString::as_ref)
            .unwrap_or("")
            .cmp(
                left.capture_time_iso
                    .as_ref()
                    .or(left.modified_iso.as_ref())
                    .map(SharedString::as_ref)
                    .unwrap_or(""),
            )
            .then_with(|| right.file_name.as_ref().cmp(left.file_name.as_ref()))
    });
    indices
}
pub(super) fn render_screenshot_loading(
    colors: &ThemeColors,
    viewport: Size<Pixels>,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let (columns, width) = grid_geometry(asset_content_width(viewport.width));
    render_manage_loading_grid(
        colors,
        viewport.height,
        columns,
        width,
        ROW_PITCH,
        GRID_GAP,
        THUMB_HEIGHT,
        cx,
    )
}

pub(super) fn render_screenshot_list(
    colors: &ThemeColors,
    _i18n: &I18n,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    filtered_indices: Rc<[usize]>,
    scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    if state.gdk_users_loading && state.gdk_users.is_empty() && version.is_gdk() {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("ManagePage.screenshots_loading_users"),
            t!("ManagePage.screenshots_loading_users_hint"),
        )
        .into_any_element();
    }

    if version.is_gdk() && state.selected_gdk_user.is_none() {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("ManagePage.screenshots_no_users"),
            t!("ManagePage.screenshots_no_users_hint"),
        )
        .into_any_element();
    }

    if state.screenshots_loading && state.screenshots.is_empty() {
        return render_screenshot_loading(colors, window.viewport_size(), cx);
    }

    if let Some(error) = state.screenshots_error.clone() {
        return error_panel(colors, error);
    }

    if filtered_indices.is_empty() {
        return empty_state(
            colors,
            "images/manage/empty.svg",
            t!("AssetManager.empty_screenshot"),
            t!("AssetManager.empty_screenshot_hint"),
        )
        .into_any_element();
    }

    let (columns, card_width) = grid_geometry(asset_content_width(window.viewport_size().width));
    let colors = *colors;
    let selecting = state.asset_selection_mode;
    let selected = state
        .selected_asset_keys
        .iter()
        .cloned()
        .collect::<std::collections::HashSet<_>>();
    let rows = filtered_indices.len().div_ceil(columns);
    let gallery = ScreenshotGallery {
        entries: state.screenshots.clone(),
        visible: filtered_indices,
    };
    let handle = UniformListScrollHandle::with_base_handle(scroll_handle.clone());
    let scroll_handle_for_event = scroll_handle.clone();

    // GPUI only materializes the visible rows. Photos request a sized decode
    // from the shared image cache, not a synchronous full-size decode per tile.
    uniform_list(
        "manage-screenshot-grid-scroll",
        rows,
        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            let current = this.thumbnails.screenshots(&gallery.entries);
            range
                .map(|row| {
                    let start = row * columns;
                    h_stack()
                        .w_full()
                        .h(px(ROW_PITCH))
                        .gap(px(GRID_GAP))
                        .children(
                            (start..(start + columns).min(gallery.visible.len())).filter_map(
                                |index| {
                                    let previous = gallery.entry(index)?;
                                    let actual_index = *gallery.visible.get(index)?;
                                    let entry = current
                                        .get(actual_index)
                                        .filter(|entry| entry.key == previous.key)
                                        .or_else(|| {
                                            current.iter().find(|entry| entry.key == previous.key)
                                        })?;
                                    let preview = this.thumbnails.screenshot(entry, &colors, cx);
                                    Some(render_screenshot_card(
                                        &colors,
                                        entry,
                                        &gallery,
                                        index,
                                        px(card_width),
                                        selecting,
                                        selecting && selected.contains(&entry.key),
                                        preview,
                                        cx,
                                    ))
                                },
                            ),
                        )
                        .into_any_element()
                })
                .collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(ROW_PITCH))
    .track_scroll(handle)
    .w_full()
    .h_full()
    .min_h(px(0.))
    .min_w(px(0.))
    .on_scroll_wheel(move |event, window, cx| {
        clamp_scroll_at_edges(&scroll_handle_for_event, event, window, cx);
    })
    .into_any_element()
}
fn render_screenshot_card(
    colors: &ThemeColors,
    entry: &ManageScreenshotEntry,
    gallery: &ScreenshotGallery,
    index: usize,
    width: Pixels,
    selecting: bool,
    selected: bool,
    preview: AnyElement,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let key = entry.key.clone();
    let check_key = key.clone();
    let click_key = key.clone();
    let keyboard_key = key.clone();
    let folder = entry.folder_path.clone();
    let gallery = gallery.clone();
    let view = cx.entity().downgrade();
    let meta = [
        entry
            .capture_time_label
            .as_ref()
            .or(entry.modified_label.as_ref()),
        entry.size_label.as_ref(),
        entry.gdk_user.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(SharedString::as_ref)
    .collect::<Vec<_>>()
    .join(" · ");
    let actions = Dropdown::with_trigger(
        (ElementId::from("screenshot-more"), entry.key.clone()),
        colors,
        px(32.),
        px(32.),
        t!("Library.more"),
        vec![
            DropdownOption::from(t!("LauncherSettings.logs.open")),
            DropdownOption::from(t!("ManagePage.delete_screenshot_title")),
        ],
        usize::MAX,
        true,
        |c, width, height, open, _, label| {
            Tooltip::new(label.clone())
                .attach(
                    center()
                        .id("screenshot-more-icon")
                        .w(width)
                        .h(height)
                        .rounded(px(7.))
                        .when(open, |s| s.bg(c.surface_hover))
                        .hover(|s| s.bg(c.surface_hover))
                        .child(themed_icon(
                            lucide_gpui::icon!(ellipsis),
                            17.,
                            c.text_primary,
                        )),
                )
                .into_any_element()
        },
        move |choice, _, cx| {
            let _ = view.update(cx, |view, cx| match choice {
                0 => view.open_path_background(folder.clone(), cx),
                1 => {
                    if let Some(entry) =
                        resolve_screenshot_by_key(cx.global::<ManagePageState>(), &key)
                    {
                        view.request_delete_screenshot(entry, cx);
                    }
                }
                _ => (),
            });
        },
    )
    .flat_trigger()
    .align_menu_end();
    let keys_gallery = gallery.clone();
    v_stack()
        .w(width)
        .h(px(CARD_HEIGHT))
        .flex_none()
        .rounded(px(17.))
        .border_1()
        .border_color(if selected {
            colors.accent
        } else {
            colors.border
        })
        .bg(colors.paper)
        .overflow_hidden()
        .child(
            div()
                .id((ElementId::from("screenshot-preview"), entry.key.clone()))
                .w_full()
                .h(px(THUMB_HEIGHT))
                .flex_none()
                .bg(colors.surface)
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(|s| s.border_2().border_color(colors.accent_text))
                .child(preview)
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        if selecting {
                            view.toggle_asset_selection(keyboard_key.clone(), cx);
                        } else {
                            open_preview(view, &keys_gallery, index, cx);
                        }
                        cx.stop_propagation();
                    }
                }))
                .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                    if !event.standard_click() {
                        return;
                    }
                    if selecting {
                        view.toggle_asset_selection(click_key.clone(), cx);
                    } else {
                        open_preview(view, &gallery, index, cx);
                    }
                })),
        )
        .child(
            h_stack()
                .w_full()
                .h(px(CAPTION_HEIGHT))
                .items_center()
                .px(px(19.))
                .gap(px(15.))
                .when(selecting, |caption| {
                    caption.child(
                        Tooltip::new(entry.file_name.clone()).attach(
                            center()
                                .id((ElementId::from("screenshot-check"), check_key.clone()))
                                .size(px(26.))
                                .tab_stop(true)
                                .cursor_pointer()
                                .child(super::layout::asset_selection_mark(colors, selected))
                                .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                                    if event.standard_click() {
                                        view.toggle_asset_selection(check_key.clone(), cx);
                                    }
                                })),
                        ),
                    )
                })
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(17.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(entry.file_name.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .text_color(colors.text_secondary)
                                .child(meta),
                        ),
                )
                .child(actions),
        )
}

#[cfg(test)]
mod preview_tests {
    use super::{grid_geometry, step_photo};

    #[test]
    fn screenshot_grid_keeps_stable_responsive_tracks() {
        assert_eq!(grid_geometry(250.), (1, 250.));
        assert_eq!(grid_geometry(548.), (2, 265.));
        assert_eq!(grid_geometry(996.), (3, 320.));
    }

    #[test]
    fn screenshot_viewer_wraps_both_ways_without_invalid_indices() {
        assert_eq!(step_photo(0, 0, true), None);
        assert_eq!(step_photo(3, 3, false), None);
        assert_eq!(step_photo(0, 1, true), Some(0));
        assert_eq!(step_photo(0, 3, false), Some(2));
        assert_eq!(step_photo(2, 3, true), Some(0));
        assert_eq!(step_photo(1, 3, true), Some(2));
    }
}
