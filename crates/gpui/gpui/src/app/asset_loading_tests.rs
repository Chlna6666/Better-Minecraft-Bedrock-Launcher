use crate::{AssetLocation, ObjectFit, SharedString, TestAppContext, px, size};
use std::{
    borrow::Cow,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct CountingImageAssets {
    bytes: Vec<u8>,
    loads: Arc<AtomicUsize>,
}

impl crate::AssetSource for CountingImageAssets {
    fn load(&self, _: &str) -> crate::Result<Option<Cow<'static, [u8]>>> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        Ok(Some(Cow::Owned(self.bytes.clone())))
    }

    fn list(&self, _: &str) -> crate::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

fn encoded_png(color: image::Rgba<u8>) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(4, 4, color)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .expect("test PNG should encode");
    bytes.into_inner()
}

fn image_assets(loads: Arc<AtomicUsize>) -> CountingImageAssets {
    CountingImageAssets {
        bytes: encoded_png(image::Rgba([255, 0, 0, 255])),
        loads,
    }
}

#[test]
fn invalidating_image_resource_reloads_active_sized_request() {
    let mut test = TestAppContext::single();
    let source = AssetLocation::Embedded(SharedString::from("replaced-icon.png"));
    let loads = Arc::new(AtomicUsize::new(0));
    let (old_request, old_pin) = test.update(|cx| {
        cx.asset_source = Arc::new(image_assets(loads.clone()));
        let request = cx
            .image_render_request(
                source.clone(),
                size(px(32.0), px(32.0)),
                1.0,
                ObjectFit::Cover,
            )
            .expect("test target should be valid");
        let pin = cx.pin_sized_image_request(&request);
        (request, pin)
    });
    test.run_until_parked();
    let old_image = test.update(|cx| {
        cx.cached_asset_lease::<crate::SizedImageLoader>(&old_request)
            .expect("old request should be cached")
            .get()
            .expect("old image should be ready")
            .expect("old image should decode")
    });

    let (new_request, new_pin) = test.update(|cx| {
        cx.asset_source = Arc::new(CountingImageAssets {
            bytes: encoded_png(image::Rgba([0, 0, 255, 255])),
            loads: loads.clone(),
        });
        cx.invalidate_image_resource(&source);
        let request = cx
            .image_render_request(
                source.clone(),
                size(px(32.0), px(32.0)),
                1.0,
                ObjectFit::Cover,
            )
            .expect("test target should be valid");
        assert_ne!(request, old_request);
        let pin = cx.pin_sized_image_request(&request);
        (request, pin)
    });
    test.run_until_parked();
    test.update(|cx| {
        let new_image = cx
            .cached_asset_lease::<crate::SizedImageLoader>(&new_request)
            .expect("new request should be cached")
            .get()
            .expect("new image should be ready")
            .expect("new image should decode");
        assert_ne!(new_image.as_bytes(0), old_image.as_bytes(0));

        cx.release_sized_image_element_pin(&old_request, old_pin, None, None);
        assert!(
            cx.cached_asset_lease::<crate::SizedImageLoader>(&old_request)
                .is_none(),
            "stale generation must retire instead of entering the idle cache"
        );
        cx.release_sized_image_element_pin(&new_request, new_pin, None, None);
    });
}

#[test]
fn sized_preload_survives_last_element_release_and_memory_trim() {
    let mut test = TestAppContext::single();
    let (request, pin, preload) = test.update(|cx| {
        cx.asset_source = Arc::new(image_assets(Arc::new(AtomicUsize::new(0))));
        let request = cx
            .image_render_request(
                AssetLocation::Embedded("leased-sized.png".into()),
                size(px(32.0), px(32.0)),
                1.0,
                ObjectFit::Cover,
            )
            .unwrap();
        let pin = cx.pin_sized_image_request(&request);
        let preload = cx.preload_sized_image(request.clone());
        (request, pin, preload)
    });
    test.run_until_parked();
    test.update(|cx| {
        cx.release_sized_image_element_pin(&request, pin, None, None);
        cx.image_pipeline_config.idle_image_bytes = 0;
        cx.trim_image_memory(crate::ImageMemoryTrimLevel::Moderate);
        assert!(
            cx.cached_asset_lease::<crate::SizedImageLoader>(&request)
                .is_some()
        );
    });
    drop(preload);
    test.update(|cx| {
        cx.trim_image_memory(crate::ImageMemoryTrimLevel::Moderate);
        assert!(
            cx.cached_asset_lease::<crate::SizedImageLoader>(&request)
                .is_none()
        );
    });
    test.run_until_parked();
}

#[test]
fn independent_image_cache_lookups_share_one_decode_and_default_asset() {
    let mut test = TestAppContext::single();
    let loads = Arc::new(AtomicUsize::new(0));
    let source = AssetLocation::Embedded("shared-cache-image.png".into());
    let (first, second) = test.update(|cx| {
        cx.asset_source = Arc::new(image_assets(loads.clone()));
        (
            crate::ImageCacheItem::shared(&source, cx),
            crate::ImageCacheItem::shared(&source, cx),
        )
    });
    test.run_until_parked();
    test.update(|cx| {
        let one = first
            .get()
            .expect("ready first lookup")
            .expect("decoded image");
        let two = second
            .get()
            .expect("ready second lookup")
            .expect("decoded image");
        let default = cx
            .fetch_asset::<crate::ResourceImageLoader>(&source)
            .get()
            .expect("ready default loader")
            .expect("decoded image");
        assert!(Arc::ptr_eq(&one, &two));
        assert!(Arc::ptr_eq(&one, &default));
        assert_eq!(loads.load(Ordering::Relaxed), 1);
        assert_eq!(cx.global_image_asset_cache_snapshot().resource_count, 1);
        drop(first);
        assert!(second.is_live());
    });
}

#[test]
fn released_small_image_is_ready_when_element_remounts() {
    let mut test = TestAppContext::single();
    let loads = Arc::new(AtomicUsize::new(0));
    let (request, pin) = test.update(|cx| {
        cx.asset_source = Arc::new(image_assets(loads.clone()));
        let request = cx
            .image_render_request(
                AssetLocation::Embedded("remounted-icon.png".into()),
                size(px(32.0), px(32.0)),
                1.0,
                ObjectFit::Cover,
            )
            .expect("test target should be valid");
        let pin = cx.pin_sized_image_request(&request);
        (request, pin)
    });
    test.run_until_parked();
    test.update(|cx| {
        let image = cx
            .cached_asset_lease::<crate::SizedImageLoader>(&request)
            .unwrap()
            .get()
            .unwrap()
            .unwrap();
        cx.release_sized_image_element_pin(&request, pin, Some(image.clone()), None);
        assert_eq!(cx.sized_image_element_ref_count_for_test(&request), 0);

        let remounted = cx.pin_sized_image_request(&request);
        let reused = cx
            .cached_asset_lease::<crate::SizedImageLoader>(&request)
            .unwrap()
            .get()
            .expect("remount must be ready without running the executor")
            .unwrap();
        assert!(Arc::ptr_eq(&image, &reused));
        assert_eq!(loads.load(Ordering::Relaxed), 1);
        cx.release_sized_image_element_pin(&request, remounted, None, None);
    });
}

#[test]
fn memory_trim_releases_idle_images_but_preserves_active_pins() {
    let mut test = TestAppContext::single();
    let (request, pin) = test.update(|cx| {
        cx.asset_source = Arc::new(image_assets(Arc::new(AtomicUsize::new(0))));
        let request = cx
            .image_render_request(
                AssetLocation::Embedded("trimmed-icon.png".into()),
                size(px(32.0), px(32.0)),
                1.0,
                ObjectFit::Cover,
            )
            .expect("test target should be valid");
        let pin = cx.pin_sized_image_request(&request);
        (request, pin)
    });
    test.run_until_parked();
    test.update(|cx| {
        cx.trim_image_memory(crate::ImageMemoryTrimLevel::Aggressive);
        assert!(
            cx.cached_asset_lease::<crate::SizedImageLoader>(&request)
                .is_some()
        );
        cx.release_sized_image_element_pin(&request, pin, None, None);
        cx.trim_image_memory(crate::ImageMemoryTrimLevel::Moderate);
        assert!(
            cx.cached_asset_lease::<crate::SizedImageLoader>(&request)
                .is_none()
        );
    });
}

#[test]
fn explicit_image_removal_retires_after_last_element_releases() {
    let mut test = TestAppContext::single();
    let (request, pin) = test.update(|cx| {
        cx.asset_source = Arc::new(image_assets(Arc::new(AtomicUsize::new(0))));
        let request = cx
            .image_render_request(
                AssetLocation::Embedded("removed-icon.png".into()),
                size(px(32.0), px(32.0)),
                1.0,
                ObjectFit::Cover,
            )
            .expect("test target should be valid");
        let pin = cx.pin_sized_image_request(&request);
        (request, pin)
    });
    test.run_until_parked();
    test.update(|cx| {
        assert!(cx.retire_image_render_request(&request, None).is_some());
        assert!(
            cx.cached_asset_lease::<crate::SizedImageLoader>(&request)
                .is_some()
        );
        cx.release_sized_image_element_pin(&request, pin, None, None);
        assert!(
            cx.cached_asset_lease::<crate::SizedImageLoader>(&request)
                .is_none()
        );
    });
}

#[test]
fn compressed_image_preload_reuses_and_removes_global_asset() {
    let cx = TestAppContext::single();
    let source = AssetLocation::Embedded(SharedString::from("missing-background.webp"));

    cx.update(|cx| {
        let initial_assets = cx.asset_entries.len();

        let _ = cx
            .preload_compressed_image_resources([source.clone()])
            .pop()
            .expect("preload lease should be returned");
        let after_first_preload = cx.asset_entries.len();

        let _ = cx
            .preload_compressed_image_resources([source.clone()])
            .pop()
            .expect("preload lease should be returned");
        let after_second_preload = cx.asset_entries.len();

        let _ = cx
            .remove_compressed_image_resource(&source)
            .expect("preloaded compressed resource should be removable");
        let after_remove = cx.asset_entries.len();

        let _ = cx
            .preload_compressed_image_resources([source])
            .pop()
            .expect("preload lease should be returned");
        let after_third_preload = cx.asset_entries.len();

        assert_eq!(after_first_preload, initial_assets + 1);
        assert_eq!(after_second_preload, after_first_preload);
        assert_eq!(after_remove, initial_assets);
        assert_eq!(after_third_preload, initial_assets + 1);
    });
}

#[test]
fn completed_compressed_preload_retires_internal_cache_entry() {
    let mut cx = TestAppContext::single();
    let source = AssetLocation::Embedded(SharedString::from("missing-completed-background.webp"));
    let initial_assets = cx.read(|cx| cx.asset_entries.len());
    let preload = cx.update(|cx| {
        let preload = cx
            .preload_compressed_image_resources([source.clone()])
            .pop()
            .expect("preload lease should be returned");
        assert_eq!(cx.asset_entries.len(), initial_assets + 1);
        preload
    });

    cx.run_until_parked();

    assert!(
        preload.get().is_some(),
        "preload lease should keep the settled result alive"
    );
    cx.read(|cx| assert_eq!(cx.asset_entries.len(), initial_assets));
    cx.update(|cx| {
        assert!(
            cx.remove_compressed_image_resource(&source).is_none(),
            "completed transient entry should no longer be retained by the app cache"
        );
    });
}

#[test]
fn sized_image_preload_reuses_target_and_compressed_cache() {
    let cx = TestAppContext::single();
    let source = AssetLocation::Embedded(SharedString::from("missing-target-background.webp"));
    let logical_size = size(px(972.0), px(600.0));

    cx.update(|cx| {
        let initial_assets = cx.asset_entries.len();

        let _ = cx
            .preload_sized_images([source.clone()], logical_size, 1.0, ObjectFit::Cover)
            .pop()
            .expect("target preload lease should be returned");
        let after_first_preload = cx.asset_entries.len();

        let _ = cx
            .preload_sized_images([source.clone()], logical_size, 1.0, ObjectFit::Cover)
            .pop()
            .expect("target preload lease should be returned");
        let after_second_preload = cx.asset_entries.len();

        let _ = cx
            .remove_sized_image(&source, logical_size, 1.0, ObjectFit::Cover)
            .expect("target preload should be removable");
        let after_target_remove = cx.asset_entries.len();

        let compressed = cx.remove_compressed_image_resource(&source);
        assert!(compressed.is_some());
        assert_eq!(after_first_preload, initial_assets + 2);
        assert_eq!(after_second_preload, after_first_preload);
        assert_eq!(after_target_remove, initial_assets + 1);
    });
}

#[test]
fn sized_image_preload_reuses_equivalent_scale_factor_targets() {
    let cx = TestAppContext::single();
    let source = AssetLocation::Embedded(SharedString::from(
        "missing-equivalent-scale-target-background.webp",
    ));
    let logical_size = size(px(972.0), px(600.0));

    cx.update(|cx| {
        let first_target = cx
            .image_render_request(source.clone(), logical_size, 1.25, ObjectFit::Cover)
            .expect("target source should be created");
        let equivalent_target = cx
            .image_render_request(source.clone(), logical_size, 1.2500001, ObjectFit::Cover)
            .expect("equivalent target source should be created");

        assert_eq!(first_target, equivalent_target);

        let initial_assets = cx.asset_entries.len();
        let _first_preload = cx.preload_sized_image(first_target);
        let after_first_preload = cx.asset_entries.len();

        let _equivalent_preload = cx.preload_sized_image(equivalent_target.clone());
        let after_second_preload = cx.asset_entries.len();

        cx.retire_image_render_request(&equivalent_target, None);
        let after_remove = cx.asset_entries.len();

        assert_eq!(after_first_preload, initial_assets + 2);
        assert_eq!(after_second_preload, after_first_preload);
        assert_eq!(after_remove, initial_assets + 1);
        assert!(cx.remove_compressed_image_resource(&source).is_some());
    });
}

#[test]
fn sized_image_preload_allows_releasing_compressed_preload() {
    let cx = TestAppContext::single();
    let source = AssetLocation::Embedded(SharedString::from("missing-consumed-background.webp"));
    let logical_size = size(px(972.0), px(600.0));

    cx.update(|cx| {
        let initial_assets = cx.asset_entries.len();

        let _ = cx
            .preload_compressed_image_resources([source.clone()])
            .pop()
            .expect("compressed preload lease should be returned");
        let after_compressed_preload = cx.asset_entries.len();

        let target = cx
            .image_render_request(source.clone(), logical_size, 1.25, ObjectFit::Cover)
            .expect("target source should be created");
        let compressed_resource = target.resource().clone();
        let _target_preload = cx.preload_sized_image(target);
        let after_target_preload = cx.asset_entries.len();
        cx.remove_compressed_image_resource(&compressed_resource);
        let after_compressed_remove = cx.asset_entries.len();

        assert_eq!(after_compressed_preload, initial_assets + 1);
        assert_eq!(after_target_preload, initial_assets + 2);
        assert_eq!(after_compressed_remove, initial_assets + 1);
        assert!(cx.remove_compressed_image_resource(&source).is_none());
    });
}

#[test]
fn sized_image_removal_keeps_compressed_preload_explicit() {
    let cx = TestAppContext::single();
    let source = AssetLocation::Embedded(SharedString::from("missing-target-background.webp"));
    let logical_size = size(px(972.0), px(600.0));

    cx.update(|cx| {
        let initial_assets = cx.asset_entries.len();

        let _ = cx.preload_compressed_image_resources([source.clone()]);
        let _ = cx.preload_sized_images([source.clone()], logical_size, 1.0, ObjectFit::Cover);
        assert_eq!(cx.asset_entries.len(), initial_assets + 2);

        let target = cx.remove_sized_image(&source, logical_size, 1.0, ObjectFit::Cover);
        let after_target_remove = cx.asset_entries.len();
        let compressed = cx.remove_compressed_image_resource(&source);

        assert!(target.is_some());
        assert_eq!(after_target_remove, initial_assets + 1);
        assert!(compressed.is_some());
        assert_eq!(cx.asset_entries.len(), initial_assets);
    });
}
