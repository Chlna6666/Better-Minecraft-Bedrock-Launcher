use super::*;
use crate::ui::components::{icon::themed_icon, tooltip::Tooltip};
use std::path::Path;

mod details;
pub(super) use details::{ScreenshotDetailsView, render_screenshot_details};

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

// Only paths from the current instance/account's enumerated screenshot entries
// are actionable. Recheck the file off-thread: it may have disappeared since paint.
fn check_image_file(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        path.is_absolute()
            && path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|ext| {
                    ["png", "jpg", "jpeg"]
                        .iter()
                        .any(|supported| ext.eq_ignore_ascii_case(supported))
                })
            && path.symlink_metadata()?.is_file(),
        "Invalid screenshot file"
    );
    Ok(())
}

fn prepare_clipboard_image(path: &Path) -> anyhow::Result<ClipboardItem> {
    use image::ImageDecoder as _;

    check_image_file(path)?;
    let file = std::fs::File::open(path)?;
    anyhow::ensure!(
        file.metadata()?.len() <= 64 << 20,
        "Screenshot exceeds 64 MiB"
    );
    let mut reader =
        image::ImageReader::new(std::io::BufReader::new(file)).with_guessed_format()?;
    anyhow::ensure!(
        matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
        ),
        "Not a PNG or JPEG image"
    );
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(160 << 20);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    // Includes an 8K UHD screenshot, but bounds the native bitmap allocation
    // even when a small monochrome PNG would expand into a large RGB image.
    anyhow::ensure!(
        u64::from(width) * u64::from(height) <= 32 << 20,
        "Screenshot exceeds 32 megapixels"
    );
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    ClipboardItem::from_bitmap(&image::DynamicImage::from_decoder(decoder)?)
}

impl ManagePageView {
    pub(super) fn close_screenshot_details(&mut self, cx: &mut Context<Self>) {
        if self.screenshot_details.take().is_some() {
            cx.notify();
        }
    }

    fn show_screenshot_details(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        if state.tab != ManageTab::Screenshot || state.asset_selection_mode {
            return;
        }
        let entries = self.thumbnails.screenshots(&state.screenshots);
        let Some(entry) = entries.iter().find(|entry| &entry.key == key).cloned() else {
            return;
        };
        let gallery = screenshot_gallery_keys(&entries, state.screenshot_search_query.trim());
        if let Some(details) = self.screenshot_details.as_ref() {
            details.update(cx, |details, cx| {
                details.set_gallery(gallery, cx);
                details.set_entry(entry, cx);
            });
        } else {
            let owner = cx.entity().downgrade();
            self.screenshot_details =
                Some(cx.new(|cx| ScreenshotDetailsView::new(owner, entry, gallery, cx)));
            // Only mounting/unmounting the modal needs a parent notification.
            cx.notify();
        }
    }

    pub(super) fn update_screenshot_details(
        &mut self,
        entries: &[ManageScreenshotEntry],
        same_scope: bool,
        layout_changed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(details) = self.screenshot_details.clone() else {
            return;
        };
        let key = details.read(cx).entry.key.clone();
        let entry = same_scope
            .then(|| entries.iter().find(|entry| entry.key == key))
            .flatten();
        if let Some(entry) = entry {
            // Refresh the gallery ordering only on a changed snapshot layout.
            // Image-only changes wake the retained drawer preview, not the grid.
            let gallery = layout_changed.then(|| {
                screenshot_gallery_keys(
                    entries,
                    cx.global::<ManagePageState>()
                        .screenshot_search_query
                        .trim(),
                )
            });
            details.update(cx, |details, cx| {
                if let Some(gallery) = gallery {
                    details.set_gallery(gallery, cx);
                }
                details.set_entry(entry.clone(), cx);
            });
        } else {
            self.close_screenshot_details(cx);
        }
    }

    fn open_screenshot(&mut self, path: SharedString, cx: &mut Context<Self>) {
        #[cfg(test)]
        let probe = cx.try_global::<preview_tests::OpenProbe>().cloned();
        let open = cx.background_executor().spawn(async move {
            check_image_file(Path::new(path.as_ref()))?;
            #[cfg(test)]
            if let Some(probe) = probe {
                probe.0.lock().unwrap().push(path.to_string());
                return Ok(());
            }
            crate::utils::open_path::open(path.to_string())
                .await
                .map_err(anyhow::Error::msg)
        });
        cx.spawn(async move |_, cx| {
            if let Err(error) = open.await {
                let _ = cx.update(|cx| {
                    toast::error(
                        cx,
                        t!(
                            "ManagePage.screenshot_open_failed",
                            error = &error.to_string()
                        ),
                    )
                });
            }
        })
        .detach();
    }

    fn copy_screenshot_path(&mut self, path: SharedString, cx: &mut Context<Self>) {
        // The most recent explicit clipboard action wins, even across formats.
        self.screenshot_copy = None;
        match cx.try_write_to_clipboard(ClipboardItem::new_string(path.to_string())) {
            Ok(()) => toast::success(cx, t!("Import.path_copied")),
            Err(error) => toast::error(
                cx,
                t!(
                    "ManagePage.screenshot_path_copy_failed",
                    error = &error.to_string()
                ),
            ),
        };
    }

    fn copy_screenshot(&mut self, path: SharedString, cx: &mut Context<Self>) {
        let prepared = cx
            .background_executor()
            .spawn(async move { prepare_clipboard_image(Path::new(path.as_ref())) });
        // Replacing the task cancels an earlier pending copy. A slow first image
        // must not overwrite a newer choice when its encode finishes last.
        self.screenshot_copy = Some(cx.spawn(async move |_, cx| {
            let item = prepared.await;
            let _ = cx.update(
                |cx| match item.and_then(|item| cx.try_write_to_clipboard(item)) {
                    Ok(()) => toast::success(cx, t!("ManagePage.screenshot_copied")),
                    Err(error) => toast::error(
                        cx,
                        t!(
                            "ManagePage.screenshot_copy_failed",
                            error = &error.to_string()
                        ),
                    ),
                },
            );
        }));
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
    filtered_screenshot_indices(&state.screenshots, signature.query.as_ref())
}

fn screenshot_gallery_keys(entries: &[ManageScreenshotEntry], query: &str) -> Vec<SharedString> {
    filtered_screenshot_indices(entries, query)
        .into_iter()
        .map(|index| entries[index].key.clone())
        .collect()
}

fn filtered_screenshot_indices(entries: &[ManageScreenshotEntry], query: &str) -> Vec<usize> {
    let mut indices = Vec::with_capacity(entries.len());
    for (index, screenshot) in entries.iter().enumerate() {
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
        let left = &entries[*left];
        let right = &entries[*right];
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
    let preview_path = entry.image_path.clone();
    let keyboard_path = preview_path.clone();
    let menu_path = preview_path.clone();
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
            DropdownOption::from(t!("ManagePage.screenshot_preview_details")),
            DropdownOption::from(t!("ManagePage.screenshot_open_system")),
            DropdownOption::from(t!("ManagePage.screenshot_copy_image")),
            DropdownOption::from(t!("ManagePage.screenshot_copy_path")),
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
                0 => view.show_screenshot_details(&key, cx),
                1 => view.open_screenshot(menu_path.clone(), cx),
                2 => view.copy_screenshot(menu_path.clone(), cx),
                3 => view.copy_screenshot_path(menu_path.clone(), cx),
                4 => view.open_path_background(folder.clone(), cx),
                5 => {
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
            Tooltip::new(if selecting {
                entry.file_name.clone()
            } else {
                t!("ManagePage.screenshot_preview_details")
            })
            .attach(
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
                        let modifiers = event.keystroke.modifiers;
                        if !selecting
                            && modifiers.secondary()
                            && modifiers.number_of_modifiers() == 1
                            && event.keystroke.key == "c"
                        {
                            view.copy_screenshot(keyboard_path.clone(), cx);
                            cx.stop_propagation();
                        } else if !selecting
                            && modifiers.secondary()
                            && modifiers.number_of_modifiers() == 1
                            && event.keystroke.key == "enter"
                        {
                            view.open_screenshot(keyboard_path.clone(), cx);
                            cx.stop_propagation();
                        } else if !modifiers.modified()
                            && matches!(event.keystroke.key.as_str(), "enter" | "space")
                        {
                            if selecting {
                                view.toggle_asset_selection(keyboard_key.clone(), cx);
                            } else {
                                view.show_screenshot_details(&keyboard_key, cx);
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
                            view.show_screenshot_details(&click_key, cx);
                        }
                    })),
            ),
        )
        .child(
            h_stack()
                .w_full()
                .h(px(CAPTION_HEIGHT))
                .items_center()
                .px(px(12.))
                .gap(px(5.))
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
                            Tooltip::new(entry.file_name.clone()).attach(
                                div()
                                    .id((ElementId::from("screenshot-name"), entry.key.clone()))
                                    .truncate()
                                    .text_size(px(13.))
                                    .line_height(px(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(entry.file_name.clone()),
                            ),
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
    use super::*;

    #[::core::prelude::v1::test]
    fn screenshot_grid_keeps_stable_responsive_tracks() {
        assert_eq!(grid_geometry(250.), (1, 250.));
        assert_eq!(grid_geometry(548.), (2, 265.));
        assert_eq!(grid_geometry(996.), (3, 320.));
    }

    #[::core::prelude::v1::test]
    fn screenshot_copy_contains_pasteable_pixels_not_a_path_or_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let original = image::RgbaImage::from_fn(641, 359, |x, y| {
            image::Rgba([(x * 30) as u8, (y * 65) as u8, 17, 103])
        });
        let png = dir.path().join("原图 #1.PNG");
        original.save(&png).unwrap();
        let jpeg = dir.path().join("screenshot.jpg");
        image::DynamicImage::ImageRgba8(original.clone())
            .to_rgb8()
            .save(&jpeg)
            .unwrap();
        for path in [png, jpeg] {
            let item = prepare_clipboard_image(&path).unwrap();
            assert!(item.text().is_none());
            let ClipboardEntry::Image(encoded) = &item.entries()[0] else {
                panic!("must be a clipboard image")
            };
            assert_eq!(encoded.format, ImageFormat::Png);
            let expected = image::open(path).unwrap().to_rgba8();
            assert_eq!(
                image::load_from_memory(encoded.bytes()).unwrap().to_rgba8(),
                expected
            );
            #[cfg(windows)]
            {
                let ClipboardEntry::Image(bmp) = &item.entries()[1] else {
                    panic!("standard Windows fallback missing")
                };
                assert_eq!(bmp.format, ImageFormat::Bmp);
                assert_eq!(
                    image::load_from_memory(bmp.bytes()).unwrap().to_rgb8(),
                    image::DynamicImage::ImageRgba8(expected).to_rgb8()
                );
            }
        }
    }

    #[derive(Clone, Default)]
    pub(super) struct OpenProbe(pub(super) Arc<std::sync::Mutex<Vec<String>>>);
    impl Global for OpenProbe {}

    struct CardProbe {
        owner: Entity<ManagePageView>,
        entry: ManageScreenshotEntry,
    }

    impl Render for CardProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.owner.update(cx, |view, cx| {
                let colors = ThemeColors::new(0., None);
                let preview = view.thumbnails.screenshot(&self.entry, &colors, cx);
                render_screenshot_card(&colors, &self.entry, px(300.), false, false, preview, cx)
            })
        }
    }

    #[gpui::test]
    fn screenshot_card_selects_inspector_and_distinguishes_system_viewer_and_clipboard_formats(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("看图 #1.png");
        let original = image::RgbaImage::from_pixel(17, 11, image::Rgba([21, 69, 37, 127]));
        original.save(&file).unwrap();
        let path = file.to_str().unwrap().to_string();
        let opens = OpenProbe::default();
        cx.update(|cx| {
            cx.set_global(ManagePageState {
                tab: ManageTab::Screenshot,
                ..Default::default()
            });
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.default_global::<toast::ToastState>();
            cx.default_global::<crate::ui::components::dropdown::DropdownOverlayState>();
            cx.set_global(opens.clone());
        });
        let entry = ManageScreenshotEntry {
            key: "fixture".into(),
            image_path: path.clone().into(),
            folder_path: dir.path().to_str().unwrap().to_owned().into(),
            file_name: "看图 #1.png".into(),
            capture_time_iso: None,
            capture_time_label: None,
            modified_iso: None,
            modified_label: None,
            size_bytes: None,
            size_label: None,
            gdk_user: None,
            asset_revision: None,
        };
        cx.update(|cx| {
            cx.update_global::<ManagePageState, _>(|state, _| {
                state.screenshots = Arc::from([entry.clone()]);
            })
        });
        let (probe, visual) = cx.add_window_view(|_, cx| CardProbe {
            owner: cx.new(ManagePageView::new),
            entry,
        });
        visual.run_until_parked();
        // A click opens in-app details. The system-viewer shortcut explicitly
        // opens the original, independently of the inspector.
        visual.simulate_click(point(px(60.), px(50.)), Modifiers::default());
        visual.run_until_parked();
        assert!(opens.0.lock().unwrap().is_empty());
        assert!(visual.update(|_, cx| {
            let card = probe.read(cx);
            card.owner
                .read(cx)
                .screenshot_details
                .as_ref()
                .is_some_and(|details| details.read(cx).entry.image_path.as_ref() == path.as_str())
        }));
        visual.update(|window, cx| {
            window.blur(cx);
            window.focus_next(cx);
        });
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        });
        visual.run_until_parked();
        assert_eq!(*opens.0.lock().unwrap(), vec![path.clone()]);
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        });
        visual.run_until_parked();
        let pasted = visual
            .update(|_, cx| cx.read_from_clipboard())
            .expect("mock clipboard image");
        let ClipboardEntry::Image(png) = &pasted.entries()[0] else {
            panic!("not pasteable as an image")
        };
        assert_eq!(
            image::load_from_memory(png.bytes()).unwrap().to_rgba8(),
            original
        );

        // Text and bitmap are distinct clipboard actions. A path selection
        // cancels any pending PNG copy before that earlier encode can publish.
        visual.update(|_, cx| {
            let owner = probe.read(cx).owner.clone();
            owner.update(cx, |owner, cx| {
                owner.copy_screenshot(path.clone().into(), cx);
                owner.copy_screenshot_path(path.clone().into(), cx);
            });
        });
        visual.run_until_parked();
        assert_eq!(
            visual
                .update(|_, cx| cx.read_from_clipboard())
                .unwrap()
                .text()
                .as_deref(),
            Some(path.as_str())
        );
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        });
        visual.run_until_parked();
        assert_eq!(
            visual.update(|_, cx| cx.read_from_clipboard()),
            Some(pasted.clone())
        );

        // A capture removed since list paint reports failure, without blanking
        // the clipboard or trying to open a directory in its place.
        std::fs::remove_file(file).unwrap();
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c cmd-enter"
        } else {
            "ctrl-c ctrl-enter"
        });
        visual.run_until_parked();
        assert_eq!(
            visual.update(|_, cx| cx.read_from_clipboard()),
            Some(pasted)
        );
        assert_eq!(opens.0.lock().unwrap().len(), 1);
        visual.update(|_, cx| {
            let owner = probe.read(cx).owner.clone();
            owner.update(cx, |owner, cx| {
                owner.update_screenshot_details(&[], true, true, cx)
            });
        });
        assert!(visual.update(|_, cx| probe.read(cx).owner.read(cx).screenshot_details.is_none()));
    }

    #[::core::prelude::v1::test]
    fn screenshot_copy_rejects_deleted_corrupt_and_non_image_paths() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("消失.png");
        assert!(check_image_file(&missing).is_err());
        std::fs::write(&missing, b"not a screenshot").unwrap();
        assert!(prepare_clipboard_image(&missing).is_err());
        let other = dir.path().join("other.txt");
        std::fs::write(&other, b"irrelevant").unwrap();
        assert!(check_image_file(&other).is_err());
        assert!(check_image_file(Path::new("https://example.com/image.png")).is_err());
    }
}
