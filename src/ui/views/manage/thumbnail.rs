use super::*;
use std::path::PathBuf;

pub(super) const MANAGE_LIST_THUMBNAIL_RADIUS_PX: f32 = 5.0;

pub(super) fn rounded_manage_thumbnail(
    colors: &ThemeColors,
    image_path: &SharedString,
    placeholder_icon: SharedString,
    background: Hsla,
) -> AnyElement {
    let radius = px(MANAGE_LIST_THUMBNAIL_RADIUS_PX);
    let ink = colors.text_secondary;
    img(PathBuf::from(image_path.as_ref()))
        .size(px(32.))
        .flex_none()
        .rounded(radius)
        .object_fit(ObjectFit::Cover)
        .render_to_bounds()
        .with_fallback(move || {
            center()
                .size(px(32.))
                .rounded(radius)
                .bg(background)
                .child(
                    svg()
                        .path(placeholder_icon.clone())
                        .size(px(16.))
                        .text_color(ink),
                )
                .into_any_element()
        })
        .into_any_element()
}

pub(super) fn placeholder(c: &ThemeColors, icon: &'static str) -> AnyElement {
    center()
        .size(px(32.))
        .flex_none()
        .child(crate::ui::components::icon::themed_icon(
            icon,
            17.,
            c.text_secondary,
        ))
        .into_any_element()
}

/// Image-only retained leaves. Page/card metadata may change independently of
/// these views, and an image generation change never needs a parent notification.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum ThumbnailRole {
    Map,
    ResourcePack,
    BehaviorPack,
    Skin,
    Cape,
    Screenshot,
}

#[derive(Clone, PartialEq)]
struct ThumbnailSpec {
    role: ThumbnailRole,
    image: Option<SharedString>,
    ink: Hsla,
    background: Hsla,
}

struct ThumbnailView {
    spec: ThumbnailSpec,
    #[cfg(test)]
    renders: usize,
}

impl Render for ThumbnailView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let role = self.spec.role;
        let ink = self.spec.ink;
        let background = self.spec.background;
        let icon = match role {
            ThumbnailRole::Map => lucide_gpui::icon!(map),
            ThumbnailRole::ResourcePack => lucide_gpui::icon!(package),
            ThumbnailRole::BehaviorPack => lucide_gpui::icon!(layers),
            ThumbnailRole::Skin => lucide_gpui::icon!(shirt),
            ThumbnailRole::Cape => lucide_gpui::icon!(wind),
            ThumbnailRole::Screenshot => lucide_gpui::icon!(image),
        };
        let fallback = move || {
            let element = center();
            match role {
                ThumbnailRole::Map => element
                    .size_full()
                    .child(crate::ui::components::icon::themed_icon(icon, 38., ink)),
                ThumbnailRole::Screenshot => element
                    .size_full()
                    .child(crate::ui::components::icon::themed_icon(icon, 22., ink)),
                ThumbnailRole::ResourcePack | ThumbnailRole::BehaviorPack => element
                    .size(px(32.))
                    .rounded(px(MANAGE_LIST_THUMBNAIL_RADIUS_PX))
                    .bg(background)
                    .child(crate::ui::components::icon::themed_icon(icon, 17., ink)),
                ThumbnailRole::Skin | ThumbnailRole::Cape => element
                    .size(px(96.))
                    .child(crate::ui::components::icon::themed_icon(icon, 48., ink)),
            }
            .into_any_element()
        };
        let Some(path) = self.spec.image.as_ref() else {
            return fallback();
        };
        // The entity and image ID stay stable across file generations. GPUI
        // keeps the previous sized-image lease until a fresh decode succeeds.
        let image = img(PathBuf::from(path.as_ref()))
            .id("managed-thumbnail-image")
            .render_to_bounds()
            .with_fallback(fallback);
        match role {
            ThumbnailRole::Map | ThumbnailRole::Screenshot => image
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            ThumbnailRole::ResourcePack | ThumbnailRole::BehaviorPack => image
                .size(px(32.))
                .flex_none()
                .rounded(px(MANAGE_LIST_THUMBNAIL_RADIUS_PX))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            ThumbnailRole::Skin | ThumbnailRole::Cape => image
                .size(px(116.))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ThumbnailKey(ThumbnailRole, SharedString);

struct Slot {
    entity: Entity<ThumbnailView>,
    spec: ThumbnailSpec,
    touched: u64,
}

const MAX_THUMBNAILS: usize = 256;

#[derive(Default)]
pub(super) struct ManagedThumbnails {
    leaves: HashMap<ThumbnailKey, Slot>,
    sequence: u64,
    assets: Option<Arc<[ManageAssetEntry]>>,
    screenshots: Option<Arc<[ManageScreenshotEntry]>>,
}

impl ManagedThumbnails {
    fn get(
        &mut self,
        key: ThumbnailKey,
        spec: ThumbnailSpec,
        cx: &mut App,
    ) -> Entity<ThumbnailView> {
        self.sequence = self.sequence.wrapping_add(1);
        if let Some(slot) = self.leaves.get_mut(&key) {
            slot.touched = self.sequence;
            if slot.spec != spec {
                slot.spec = spec.clone();
                slot.entity.update(cx, |view, cx| {
                    view.spec = spec;
                    cx.notify();
                });
            }
            return slot.entity.clone();
        }
        if self.leaves.len() >= MAX_THUMBNAILS
            && let Some(oldest) = self
                .leaves
                .iter()
                .min_by_key(|(_, slot)| slot.touched)
                .map(|(key, _)| key.clone())
        {
            self.leaves.remove(&oldest);
        }
        let entity = cx.new(|_| ThumbnailView {
            spec: spec.clone(),
            #[cfg(test)]
            renders: 0,
        });
        self.leaves.insert(
            key,
            Slot {
                entity: entity.clone(),
                spec,
                touched: self.sequence,
            },
        );
        entity
    }

    pub(super) fn asset(
        &mut self,
        asset: &ManageAssetEntry,
        role: ThumbnailRole,
        colors: &ThemeColors,
        cx: &mut App,
    ) -> AnyElement {
        self.get(
            ThumbnailKey(role, asset.file_path.clone()),
            ThumbnailSpec {
                role,
                image: asset.primary_image_path().cloned(),
                ink: colors.text_secondary,
                background: colors.surface,
            },
            cx,
        )
        .into_any_element()
    }

    pub(super) fn screenshot(
        &mut self,
        row: &ManageScreenshotEntry,
        colors: &ThemeColors,
        cx: &mut App,
    ) -> AnyElement {
        let role = ThumbnailRole::Screenshot;
        self.get(
            ThumbnailKey(role, row.image_path.clone()),
            ThumbnailSpec {
                role,
                image: Some(row.image_path.clone()),
                ink: colors.text_secondary,
                background: colors.surface,
            },
            cx,
        )
        .into_any_element()
    }

    fn update_slot(
        slot: &mut Slot,
        image: Option<SharedString>,
        paths: &HashSet<&std::path::Path>,
        cx: &mut App,
    ) -> bool {
        let changed = slot.spec.image != image
            || image
                .as_ref()
                .is_some_and(|path| paths.contains(std::path::Path::new(path.as_ref())));
        if changed {
            slot.spec.image = image.clone();
            slot.entity.update(cx, |view, cx| {
                view.spec.image = image;
                cx.notify();
            });
        }
        changed
    }

    pub(super) fn latest_asset(
        &self,
        key: &SharedString,
        path: Option<&SharedString>,
    ) -> Option<&ManageAssetEntry> {
        self.assets
            .as_ref()?
            .iter()
            .find(|entry| &entry.key == key && path.is_none_or(|path| &entry.file_path == path))
    }

    pub(super) fn assets(&self, fallback: &Arc<[ManageAssetEntry]>) -> Arc<[ManageAssetEntry]> {
        self.assets.as_ref().unwrap_or(fallback).clone()
    }

    pub(super) fn screenshots(
        &self,
        fallback: &Arc<[ManageScreenshotEntry]>,
    ) -> Arc<[ManageScreenshotEntry]> {
        self.screenshots.as_ref().unwrap_or(fallback).clone()
    }

    pub(super) fn update_assets(
        &mut self,
        rows: &Arc<[ManageAssetEntry]>,
        changed_paths: &[PathBuf],
        cx: &mut App,
    ) -> bool {
        self.assets = Some(rows.clone());
        let paths: HashSet<_> = changed_paths.iter().map(PathBuf::as_path).collect();
        let mut changed = false;
        for row in rows.iter() {
            use super::state::ManageAssetKind;
            let roles: &[ThumbnailRole] = match row.kind {
                ManageAssetKind::Map => &[ThumbnailRole::Map],
                ManageAssetKind::ResourcePack => {
                    &[ThumbnailRole::ResourcePack, ThumbnailRole::BehaviorPack]
                }
                ManageAssetKind::SkinPack => &[ThumbnailRole::Skin],
                ManageAssetKind::Cape => &[ThumbnailRole::Cape],
                ManageAssetKind::Mod => &[],
            };
            for role in roles {
                if let Some(slot) = self
                    .leaves
                    .get_mut(&ThumbnailKey(*role, row.file_path.clone()))
                {
                    changed |=
                        Self::update_slot(slot, row.primary_image_path().cloned(), &paths, cx);
                }
            }
        }
        changed
    }

    pub(super) fn update_screenshots(
        &mut self,
        rows: &Arc<[ManageScreenshotEntry]>,
        changed_paths: &[PathBuf],
        cx: &mut App,
    ) -> bool {
        self.screenshots = Some(rows.clone());
        let paths: HashSet<_> = changed_paths.iter().map(PathBuf::as_path).collect();
        let mut changed = false;
        for row in rows.iter() {
            if let Some(slot) = self.leaves.get_mut(&ThumbnailKey(
                ThumbnailRole::Screenshot,
                row.image_path.clone(),
            )) {
                changed |= Self::update_slot(slot, Some(row.image_path.clone()), &paths, cx);
            }
        }
        changed
    }
}

/// Captured row order remains valid until a structural update replaces the
/// list. Read the newest row by the captured key when a retained processor is
/// called again (e.g. after scrolling an old offscreen image into view).
pub(super) fn current_asset<'a>(
    previous: &'a [ManageAssetEntry],
    current: &'a [ManageAssetEntry],
    index: usize,
) -> Option<&'a ManageAssetEntry> {
    let previous = previous.get(index)?;
    let same =
        |row: &&ManageAssetEntry| row.key == previous.key && row.file_path == previous.file_path;
    current
        .get(index)
        .filter(same)
        .or_else(|| current.iter().find(same))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ThreePhotos {
        pool: ManagedThumbnails,
        leaves: Vec<Entity<ThumbnailView>>,
        rows: Arc<[ManageScreenshotEntry]>,
    }

    impl Render for ThreePhotos {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            h_stack().children(
                self.leaves
                    .iter()
                    .map(|leaf| div().size(px(72.)).child(leaf.clone())),
            )
        }
    }

    #[gpui::test]
    fn only_the_changed_thumbnail_leaf_is_notified(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let paths = (0..3)
            .map(|index| {
                let path = fixture.path().join(format!("photo-{index}.png"));
                image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
                    .save(&path)
                    .unwrap();
                path
            })
            .collect::<Vec<_>>();
        let rows: Arc<[_]> = paths
            .iter()
            .map(|path| ManageScreenshotEntry {
                key: path.to_string_lossy().into_owned().into(),
                image_path: path.to_string_lossy().into_owned().into(),
                asset_revision: None,
                folder_path: fixture.path().to_string_lossy().into_owned().into(),
                file_name: path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
                    .into(),
                capture_time_iso: None,
                capture_time_label: None,
                modified_iso: None,
                modified_label: None,
                size_bytes: None,
                size_label: None,
                gdk_user: None,
            })
            .collect::<Vec<_>>()
            .into();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut pool = ManagedThumbnails::default();
            let leaves = rows
                .iter()
                .map(|row| {
                    let role = ThumbnailRole::Screenshot;
                    pool.get(
                        ThumbnailKey(role, row.image_path.clone()),
                        ThumbnailSpec {
                            role,
                            image: Some(row.image_path.clone()),
                            ink: rgb(0x808080).into(),
                            background: rgb(0x000000).into(),
                        },
                        cx,
                    )
                })
                .collect();
            ThreePhotos { pool, leaves, rows }
        });
        cx.run_until_parked();
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let counts = |view: &Entity<ThreePhotos>, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, cx| {
                view.leaves
                    .iter()
                    .map(|leaf| leaf.read(cx).renders)
                    .collect::<Vec<_>>()
            })
        };
        let baseline = counts(&view, cx);
        assert!(baseline.iter().all(|count| *count > 0));
        view.update(cx, |view, cx| {
            assert!(!view.pool.update_screenshots(&view.rows, &[], cx));
        });
        cx.run_until_parked();
        assert_eq!(counts(&view, cx), baseline);

        image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 255, 255]))
            .save(&paths[1])
            .unwrap();
        // Exercise the production ordering including GPUI resource generation
        // invalidation. Measure Render owner calls (not GPU damage regions).
        view.update(cx, |view, cx| {
            ImageSource::from(paths[1].as_path()).remove_asset(cx);
            assert!(view.pool.update_screenshots(&view.rows, &paths[1..2], cx));
        });
        cx.run_until_parked();
        let after = counts(&view, cx);
        eprintln!("thumbnail Render calls: baseline {baseline:?}, replacement {after:?}");
        assert_eq!(after[0], baseline[0], "stable preceding thumbnail rebuilt");
        assert!(after[1] > baseline[1], "changed thumbnail did not render");
        assert_eq!(after[2], baseline[2], "stable following thumbnail rebuilt");
    }
}
