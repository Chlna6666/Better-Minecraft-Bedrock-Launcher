//! Screenshot details in the shared right-side photo sheet.
use super::*;
use crate::ui::components::{button::secondary_button, dialog};
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
struct ImageInfo {
    format: image::ImageFormat,
    width: u32,
    height: u32,
}

fn read_image_info(path: &Path) -> anyhow::Result<ImageInfo> {
    check_image_file(path)?;
    let reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let format = reader
        .format()
        .filter(|format| matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg))
        .ok_or_else(|| anyhow::anyhow!("Unsupported image format"))?;
    // Read only the image header, never a full-resolution pixel buffer.
    let (width, height) = reader.into_dimensions()?;
    Ok(ImageInfo {
        format,
        width,
        height,
    })
}

pub(in crate::ui::views::manage) struct ScreenshotDetailsView {
    owner: WeakEntity<ManagePageView>,
    pub(super) entry: ManageScreenshotEntry,
    gallery: Vec<SharedString>,
    dismiss: modal::DismissHandle,
    info: Option<Result<ImageInfo, ()>>,
    revision: u64,
    probe: Option<Task<()>>,
}

impl ScreenshotDetailsView {
    pub(super) fn new(
        owner: WeakEntity<ManagePageView>,
        entry: ManageScreenshotEntry,
        gallery: Vec<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            owner,
            entry,
            gallery,
            dismiss: modal::DismissHandle::new(),
            info: None,
            revision: 0,
            probe: None,
        };
        this.probe(cx);
        this
    }

    pub(super) fn set_entry(&mut self, entry: ManageScreenshotEntry, cx: &mut Context<Self>) {
        if self.entry == entry {
            return;
        }
        let changed_image = self.entry.image_path != entry.image_path
            || self.entry.asset_revision != entry.asset_revision
            || self.entry.modified_iso != entry.modified_iso
            || self.entry.size_bytes != entry.size_bytes;
        self.entry = entry;
        if changed_image {
            self.probe(cx);
        }
        cx.notify();
    }

    pub(super) fn set_gallery(&mut self, gallery: Vec<SharedString>, cx: &mut Context<Self>) {
        if self.gallery != gallery {
            self.gallery = gallery;
            cx.notify();
        }
    }

    fn position(&self) -> (usize, usize) {
        self.gallery
            .iter()
            .position(|key| key == &self.entry.key)
            .map_or((1, 1), |index| (index + 1, self.gallery.len()))
    }

    fn navigate(&mut self, next: bool, cx: &mut Context<Self>) {
        let Some(index) = self.gallery.iter().position(|key| key == &self.entry.key) else {
            return;
        };
        let Some(index) = step_index(index, self.gallery.len(), next) else {
            return;
        };
        let key = &self.gallery[index];
        // Read the latest retained snapshot rather than the old gallery metadata.
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let entries = owner
            .read(cx)
            .thumbnails
            .screenshots(&cx.global::<ManagePageState>().screenshots);
        if let Some(entry) = entries.iter().find(|entry| &entry.key == key).cloned() {
            self.set_entry(entry, cx);
        }
    }

    fn probe(&mut self, cx: &mut Context<Self>) {
        self.revision = self.revision.wrapping_add(1);
        let generation = self.revision;
        self.info = None;
        let path = self.entry.image_path.clone();
        let work = cx
            .background_executor()
            .spawn(async move { read_image_info(Path::new(path.as_ref())).map_err(|_| ()) });
        self.probe = Some(cx.spawn(async move |view, cx| {
            let info = work.await;
            let _ = view.update(cx, |view, cx| {
                if view.revision == generation {
                    view.info = Some(info);
                    cx.notify();
                }
            });
        }));
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let path = self.entry.image_path.clone();
        let _ = self
            .owner
            .update(cx, |owner, cx| owner.open_screenshot(path, cx));
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let path = self.entry.image_path.clone();
        let _ = self
            .owner
            .update(cx, |owner, cx| owner.copy_screenshot(path, cx));
    }
}

const SHEET_WIDTH: f32 = 530.;
const IMAGE_RADIUS: f32 = 7.;

fn step_index(index: usize, count: usize, next: bool) -> Option<usize> {
    if count <= 1 || index >= count {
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

/// Mount the existing photo drawer. The main list never participates in
/// sizing the sheet, so opening and closing cannot reflow its cards.
pub(in crate::ui::views::manage) fn render_screenshot_details(
    details: &Entity<ScreenshotDetailsView>,
    colors: &ThemeColors,
    owner: WeakEntity<ManagePageView>,
    cx: &App,
) -> AnyElement {
    let dismiss = details.read(cx).dismiss.clone();
    let id = details.entity_id();
    let keys = details.downgrade();
    modal::dismissible_layer(
        details.clone(),
        colors.backdrop,
        Rc::new(move |cx| {
            let _ = owner.update(cx, |owner, cx| {
                if owner.screenshot_details.as_ref().map(Entity::entity_id) == Some(id) {
                    owner.close_screenshot_details(cx);
                }
            });
        }),
        modal::DismissOptions::default()
            .right_sheet(px(SHEET_WIDTH))
            .on_sheet_key(Rc::new(move |key, cx| {
                if key.modifiers.secondary() && key.modifiers.number_of_modifiers() == 1 {
                    match key.key.as_str() {
                        "c" => {
                            let _ = keys.update(cx, |details, cx| details.copy(cx));
                        }
                        "enter" => {
                            let _ = keys.update(cx, |details, cx| details.open(cx));
                        }
                        _ => return false,
                    }
                    return true;
                }
                if key.modifiers.modified() {
                    return false;
                }
                match key.key.as_str() {
                    "left" => {
                        let _ = keys.update(cx, |details, cx| details.navigate(false, cx));
                    }
                    "right" => {
                        let _ = keys.update(cx, |details, cx| details.navigate(true, cx));
                    }
                    _ => return false,
                }
                true
            }))
            .with_handle(dismiss),
    )
}

/// Compute the *image's* rectangle, not a larger decorated container. A
/// portrait is centred; landscapes use the available width without clipping.
fn preview_size(available_width: f32, max_height: f32, actual: Option<&ImageInfo>) -> Size<Pixels> {
    let ratio = actual
        .filter(|info| info.width > 0 && info.height > 0)
        .map_or(16. / 9., |info| info.width as f32 / info.height as f32);
    let width = available_width.max(1.).min(max_height.max(1.) * ratio);
    size(px(width), px(width / ratio))
}

fn field(colors: &ThemeColors, id: &'static str, label: SharedString, value: SharedString) -> Div {
    v_stack()
        .min_w(px(0.))
        .gap(px(3.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(label),
        )
        .child(
            Tooltip::new(value.clone()).attach(
                div()
                    .id(id)
                    .min_w(px(0.))
                    .w_full()
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(value),
            ),
        )
}

impl Render for ScreenshotDetailsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.global::<ThemeState>().colors(window.animation_time());
        let entry = &self.entry;
        let unknown = || t!("common.unknown");
        let info = self.info.as_ref().and_then(|result| result.as_ref().ok());
        let (format, dimensions) = match self.info.as_ref() {
            Some(Ok(info)) => (
                SharedString::from(match info.format {
                    image::ImageFormat::Png => "PNG",
                    image::ImageFormat::Jpeg => "JPEG",
                    _ => "",
                }),
                SharedString::from(format!("{} × {}", info.width, info.height)),
            ),
            Some(Err(())) => (unknown(), unknown()),
            None => (t!("common.loading"), t!("common.loading")),
        };
        let filename = entry.file_name.clone();
        let path = entry.image_path.clone();
        let folder = entry.folder_path.clone();
        let size = entry
            .size_label
            .clone()
            .or_else(|| {
                entry
                    .size_bytes
                    .map(|size| SharedString::from(format!("{size} B")))
            })
            .unwrap_or_else(unknown);
        let captured = entry
            .capture_time_label
            .clone()
            .or_else(|| entry.capture_time_iso.clone())
            .unwrap_or_else(unknown);
        let modified = entry
            .modified_label
            .clone()
            .or_else(|| entry.modified_iso.clone())
            .unwrap_or_else(unknown);
        let width = (window.viewport_size().width / px(1.)).min(SHEET_WIDTH);
        let inset = if width < 440. { 14. } else { 18. };
        let image_size = preview_size(
            width - inset * 2. - 4.,
            (window.viewport_size().height / px(1.) * 0.49).clamp(90., 550.),
            info,
        );
        let ink = colors.text_secondary;
        let fallback_label = t!("Import.preview_unavailable");
        let image = img(PathBuf::from(path.as_ref()))
            .id("screenshot-drawer-image")
            .w(image_size.width)
            .h(image_size.height)
            .rounded(px(IMAGE_RADIUS))
            .object_fit(ObjectFit::Contain)
            .render_to_bounds()
            .with_fallback(move || {
                center()
                    .size_full()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(ink)
                            .child(fallback_label.clone()),
                    )
                    .into_any_element()
            });
        // No fixed grey backdrop, border or padded image frame. Only the
        // actual image has small corners, even for a portrait screenshot.
        let preview = h_stack().w_full().justify_center().child(
            Tooltip::new(t!("ManagePage.screenshot_open_system")).attach(
                div()
                    .id("screenshot-drawer-preview")
                    .debug_selector(|| "screenshot-drawer-photo".to_string())
                    .w(image_size.width)
                    .h(image_size.height)
                    .flex_none()
                    .cursor_pointer()
                    .tab_stop(true)
                    .child(image)
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if event.standard_click() {
                            this.open(cx);
                        }
                    })),
            ),
        );
        let dismiss = self.dismiss.clone();
        let header = dialog::title_bar_with_content(
            &colors,
            div().flex_1().min_w(px(0.)).child(
                Tooltip::new(filename.clone()).attach(
                    div()
                        .id("screenshot-drawer-name")
                        .w_full()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(18.))
                        .line_height(px(26.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(filename),
                ),
            ),
            None,
            true,
            move |cx| dismiss.dismiss(cx),
        );
        let body = v_stack()
            .id("screenshot-drawer-scroll")
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_y_scrollbar()
            .px(px(inset))
            .pt(px(4.))
            .pb(px(12.))
            .gap(px(13.))
            .child(preview)
            .child(
                h_stack()
                    .w_full()
                    .gap(px(12.))
                    .child(
                        field(
                            &colors,
                            "ss-format",
                            t!("ManagePage.screenshot_format"),
                            format,
                        )
                        .flex_1(),
                    )
                    .child(
                        field(
                            &colors,
                            "ss-resolution",
                            t!("ManagePage.screenshot_resolution"),
                            dimensions,
                        )
                        .flex_1(),
                    )
                    .child(
                        field(&colors, "ss-size", t!("ManagePage.screenshot_size"), size).flex_1(),
                    ),
            )
            .child(
                h_stack()
                    .w_full()
                    .gap(px(12.))
                    .child(
                        field(
                            &colors,
                            "ss-captured",
                            t!("ManagePage.screenshot_captured"),
                            captured,
                        )
                        .flex_1(),
                    )
                    .child(
                        field(
                            &colors,
                            "ss-modified",
                            t!("ManagePage.screenshot_modified"),
                            modified,
                        )
                        .flex_1(),
                    ),
            )
            .child(
                v_stack()
                    .min_w(px(0.))
                    .gap(px(3.))
                    .child(field(
                        &colors,
                        "ss-path",
                        t!("ManagePage.screenshot_path"),
                        path.clone(),
                    ))
                    .child(
                        h_stack()
                            .flex_wrap()
                            .gap(px(4.))
                            .child(
                                ghost_button(
                                    &colors,
                                    "ss-copy-path",
                                    t!("ManagePage.screenshot_copy_path"),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let _ = this.owner.update(cx, |owner, cx| {
                                            owner.copy_screenshot_path(path.clone(), cx)
                                        });
                                    },
                                )),
                            )
                            .child(
                                ghost_button(&colors, "ss-folder", t!("PackDetails.folder"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let _ = this.owner.update(cx, |owner, cx| {
                                            owner.open_path_background(folder.clone(), cx)
                                        });
                                    })),
                            ),
                    ),
            );
        let (index, count) = self.position();
        let navigation = h_stack()
            .items_center()
            .gap(px(5.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(colors.text_secondary)
                    .child(format!("{index} / {count}")),
            )
            .when(count > 1, |nav| {
                nav.child(
                    Tooltip::new(t!("ManagePage.previous_screenshot")).attach(
                        icon_action(&colors, "ss-previous", lucide_gpui::icon!(chevron_left))
                            .size(px(30.))
                            .on_click(cx.listener(|this, _, _, cx| this.navigate(false, cx))),
                    ),
                )
                .child(
                    Tooltip::new(t!("ManagePage.next_screenshot")).attach(
                        icon_action(&colors, "ss-next", lucide_gpui::icon!(chevron_right))
                            .size(px(30.))
                            .on_click(cx.listener(|this, _, _, cx| this.navigate(true, cx))),
                    ),
                )
            });
        let actions = h_stack()
            .debug_selector(|| "screenshot-drawer-actions".to_string())
            .flex_none()
            .min_w(px(0.))
            .px(px(inset))
            .py(px(12.))
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .border_t_1()
            .border_color(colors.border)
            .child(navigation)
            .child(
                h_stack()
                    .min_w(px(0.))
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        secondary_button(
                            &colors,
                            "ss-copy",
                            t!("ManagePage.screenshot_copy_image"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                    )
                    .child(
                        primary_button(&colors, "ss-open", t!("ManagePage.screenshot_open_system"))
                            .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                    ),
            );
        v_stack()
            .id("manage-screenshot-preview")
            .debug_selector(|| "screenshot-drawer-shell".to_string())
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
            .child(header)
            .child(body)
            .child(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DrawerFixture {
        owner: Entity<ManagePageView>,
        version: ManagedVersionEntry,
        _subscription: Subscription,
    }

    impl Render for DrawerFixture {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let colors = cx.global::<ThemeState>().colors(window.animation_time());
            let viewport = window.viewport_size();
            let grid = self.owner.update(cx, |owner, cx| {
                let state = cx.global::<ManagePageState>().clone();
                let i18n = cx.global::<I18n>().clone();
                render_screenshot_list(
                    &colors,
                    &i18n,
                    &self.version,
                    &state,
                    Rc::from([0]),
                    &owner.screenshot_scroll_handle.clone(),
                    window,
                    cx,
                )
            });
            let overlay = super::super::dialogs::render_manage_overlay(
                &colors,
                cx.global::<I18n>(),
                &self.owner,
                viewport,
                cx,
            );
            div()
                .size_full()
                .relative()
                .child(
                    div()
                        .debug_selector(|| "fixture-screenshot-grid".to_string())
                        .size_full()
                        .child(grid),
                )
                .children(overlay)
        }
    }

    #[gpui::test]
    fn drawer_overlay_keeps_the_grid_and_has_a_real_responsive_image(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp
            .path()
            .join("Screenshot with a very long name 2026-12-31.png");
        image::RgbImage::from_fn(641, 359, |x, y| {
            image::Rgb([(x * 3) as u8, (y * 7) as u8, 120])
        })
        .save(&path)
        .unwrap();
        let entry = ManageScreenshotEntry {
            key: "fixture".into(),
            image_path: path.to_str().unwrap().to_owned().into(),
            folder_path: tmp.path().to_str().unwrap().to_owned().into(),
            file_name: path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
                .into(),
            asset_revision: None,
            capture_time_iso: None,
            capture_time_label: None,
            modified_iso: None,
            modified_label: None,
            size_bytes: Some(std::fs::metadata(&path).unwrap().len()),
            size_label: None,
            gdk_user: None,
        };
        let version = ManagedVersionEntry {
            folder: "fixture".into(),
            name: "fixture".into(),
            version: "26.70".into(),
            manifest_version: "1.26.70.3".into(),
            path: "isolated-fixture".into(),
            kind: "uwp".into(),
            icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Default::default(),
        };
        cx.update(|cx| {
            cx.set_global(ManagePageState {
                tab: ManageTab::Screenshot,
                screenshots: Arc::from([entry]),
                screenshots_loaded: true,
                ..Default::default()
            });
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.default_global::<toast::ToastState>();
            cx.default_global::<crate::ui::components::dropdown::DropdownOverlayState>();
        });
        let (_, visual) = cx.add_window_view(|_, cx| {
            let owner = cx.new(ManagePageView::new);
            let subscription = cx.observe(&owner, |_, _, cx| cx.notify());
            DrawerFixture {
                owner,
                version,
                _subscription: subscription,
            }
        });
        visual.simulate_resize(size(px(1069.), px(660.)));
        visual.run_until_parked();
        let before = visual.debug_bounds("fixture-screenshot-grid").unwrap();
        visual.simulate_click(point(px(60.), px(50.)), Modifiers::default());
        visual.run_until_parked();
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(500));
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds("fixture-screenshot-grid"), Some(before));
        let drawer = visual.debug_bounds("screenshot-drawer-shell").unwrap();
        assert_eq!(drawer.size.width, px(530.));
        let preview = visual.debug_bounds("screenshot-drawer-photo").unwrap();
        assert!((preview.size.width / preview.size.height - 641. / 359.).abs() < 0.01);
        visual.simulate_resize(size(px(420.), px(450.)));
        visual.run_until_parked();
        let drawer = visual.debug_bounds("screenshot-drawer-shell").unwrap();
        assert_eq!(drawer.size.width, px(420.));
        let footer = visual.debug_bounds("screenshot-drawer-actions").unwrap();
        assert!(footer.bottom() <= drawer.bottom() + px(1.));
        let close = visual.debug_bounds("dialog-close").unwrap();
        visual.simulate_click(close.center(), Modifiers::default());
        visual.run_until_parked();
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(500));
        visual.run_until_parked();
        assert!(visual.debug_bounds("screenshot-drawer-shell").is_none());
    }

    #[::core::prelude::v1::test]
    fn drawer_image_is_the_true_uncropped_rect() {
        let image = |width, height| ImageInfo {
            format: image::ImageFormat::Png,
            width,
            height,
        };
        let landscape = preview_size(490., 323., Some(&image(1920, 1080)));
        assert_eq!(landscape.width, px(490.));
        assert!((landscape.height / px(1.) - 275.625).abs() < 0.01);
        let portrait = preview_size(490., 323., Some(&image(1080, 1920)));
        assert_eq!(portrait.height, px(323.));
        assert!((portrait.width / px(1.) - 181.6875).abs() < 0.01);
        assert_eq!(IMAGE_RADIUS, 7.);
    }

    #[::core::prelude::v1::test]
    fn drawer_gallery_wraps_without_navigating_single_or_missing_image() {
        assert_eq!(step_index(0, 3, false), Some(2));
        assert_eq!(step_index(2, 3, true), Some(0));
        assert_eq!(step_index(0, 1, true), None);
        assert_eq!(step_index(3, 3, false), None);
    }

    #[::core::prelude::v1::test]
    fn inspector_reads_actual_dimensions_without_decoding_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("截图.PNG");
        image::RgbImage::from_pixel(641, 359, image::Rgb([7, 13, 19]))
            .save(&file)
            .unwrap();
        let info = read_image_info(&file).unwrap();
        assert_eq!(
            info,
            ImageInfo {
                format: image::ImageFormat::Png,
                width: 641,
                height: 359
            }
        );
        std::fs::write(&file, b"broken").unwrap();
        assert!(read_image_info(&file).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(read_image_info(&file).is_err());
    }
}
