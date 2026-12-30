use std::{
    any::{Any, TypeId},
    rc::Rc,
    sync::Arc,
};

use crate::{
    AnyWindowHandle, Asset, AssetLease, AssetLocation, AssetRetentionPolicy,
    CompressedImagePreload, CompressedImageSource, EntityId, ImageCacheError,
    ImageMemoryTrimLevel, ImagePipelineConfig, ImageRenderRequest, ObjectFit, Pixels, RenderImage,
    Size, SizedImagePreload, Window, drop_image_asset_retained, hash,
};
use anyhow::Result;

use super::App;

type AssetId = (TypeId, u64);

mod idle_images;
mod residency;
pub(super) use idle_images::IdleImageCache;
pub(super) use residency::ImageResidency;

struct OwnedAssetEntry<T>
where
    T: Clone + Send + 'static,
{
    identity: Rc<()>,
    lease: AssetLease<T>,
    retire_when_unpinned: bool,
}

impl<T> OwnedAssetEntry<T>
where
    T: Clone + Send + 'static,
{
    fn new<A>(source: &A::Source, asset_id: AssetId, cx: &mut App) -> Self
    where
        A: Asset<Output = T>,
    {
        let lease = AssetLease::spawn(A::load(source.clone(), cx), cx);
        let identity = Rc::new(());

        if residency::is_image_asset(asset_id.0) {
            let completion = lease.completion_signal();
            cx.spawn(async move |cx| {
                if completion.wait().await {
                    if let Err(error) = cx.update(|cx| {
                        cx.image_residency.needs_scan = true;
                        cx.enforce_image_cache_budget(Some(asset_id));
                    }) {
                        log::debug!("image budget completion ended with application: {error}");
                    }
                }
            })
            .detach();
        }

        if A::RETENTION == AssetRetentionPolicy::TransientAfterReady {
            let completion = lease.completion_signal();
            let weak_identity = Rc::downgrade(&identity);
            cx.spawn(async move |cx| {
                if !completion.wait().await {
                    return;
                }
                let Some(identity) = weak_identity.upgrade() else {
                    return;
                };
                let _ = cx.update(move |cx| {
                    let is_same_entry = cx
                        .asset_entries
                        .get(&asset_id)
                        .and_then(|entry| entry.downcast_ref::<OwnedAssetEntry<T>>())
                        .is_some_and(|entry| Rc::ptr_eq(&entry.identity, &identity));
                    if is_same_entry {
                        cx.asset_entries.remove(&asset_id);
                    }
                });
            })
            .detach();
        }

        Self {
            identity,
            lease,
            retire_when_unpinned: false,
        }
    }

    fn get(&self) -> Option<T> {
        self.lease.get()
    }

    fn lease(&self) -> AssetLease<T> {
        self.lease.clone()
    }

    fn pin_count(&self) -> usize {
        self.lease.pin_count()
    }

    fn shares_pin(&self, pin: &crate::AssetPin<T>) -> bool {
        pin.shares_load(&self.lease)
    }

    fn into_lease(self) -> AssetLease<T> {
        self.lease
    }

    fn use_by(
        &self,
        window: AnyWindowHandle,
        view: EntityId,

    ) -> Option<T> {
        self.lease.use_by(window, view)
    }
}

pub(super) fn cached_asset_output<T>(entry: &dyn Any) -> Option<T>
where
    T: Clone + Send + 'static,
{
    entry.downcast_ref::<OwnedAssetEntry<T>>()?.get()
}

#[cfg(test)]
#[path = "asset_loading_tests.rs"]
mod asset_loading_tests;

impl App {
    fn asset_entry<A: Asset>(&mut self, source: &A::Source) -> &OwnedAssetEntry<A::Output> {
        let asset_id = (TypeId::of::<A>(), hash(source));
        if residency::is_image_asset(asset_id.0) {
            self.image_residency.touch(asset_id);
        }
        if !self.asset_entries.contains_key(&asset_id) {
            let entry = OwnedAssetEntry::new::<A>(source, asset_id, self);
            self.asset_entries.insert(asset_id, Box::new(entry));
            if residency::is_image_asset(asset_id.0) {
                self.image_residency.needs_scan = true;
            }
        }
        self.asset_entries
            .get(&asset_id)
            .and_then(|entry| entry.downcast_ref::<OwnedAssetEntry<A::Output>>())
            .expect("asset cache entries are keyed by asset type")
    }

    pub(crate) fn cached_asset_lease<A: Asset>(
        &self,
        source: &A::Source,
    ) -> Option<AssetLease<A::Output>> {
        let asset_id = (TypeId::of::<A>(), hash(source));
        self.asset_entries
            .get(&asset_id)
            .and_then(|entry| entry.downcast_ref::<OwnedAssetEntry<A::Output>>())
            .map(OwnedAssetEntry::lease)
    }

    pub(crate) fn use_asset_in_window<A: Asset>(
        &mut self,
        source: &A::Source,
        window: AnyWindowHandle,
        view: EntityId,

    ) -> Option<A::Output> {
        let result = self
            .asset_entry::<A>(source)
            .use_by(window, view);
        if residency::is_image_asset(TypeId::of::<A>()) {
            self.enforce_image_cache_budget(Some((TypeId::of::<A>(), hash(source))));
        }
        result
    }

    /// Trims idle image state without applying byte ceilings to active images.
    pub fn trim_image_memory(&mut self, level: ImageMemoryTrimLevel) {
        let bitmap_pool_limit = match level {
            ImageMemoryTrimLevel::Light => {
                self.image_pipeline_config
                    .bitmap_pool_bytes
                    .saturating_mul(3)
                    / 4
            }
            ImageMemoryTrimLevel::Moderate | ImageMemoryTrimLevel::Aggressive => 0,
        };
        crate::assets::trim_global_bitmap_pool_to(bitmap_pool_limit);
        crate::trim_compressed_cache();

        self.trim_image_residency(matches!(
            level,
            ImageMemoryTrimLevel::Moderate | ImageMemoryTrimLevel::Aggressive
        ));

        crate::trim_compressed_cache();
    }

    /// Remove an asset from GPUI's cache.
    pub fn remove_asset<A: Asset>(&mut self, source: &A::Source) {
        drop(self.take_asset::<A>(source));
    }

    pub(crate) fn image_resource_generation(&self, resource: &AssetLocation) -> u64 {
        self.image_resource_generations
            .get(resource)
            .copied()
            .unwrap_or(0)
    }

    /// Invalidates cached decoded images and compressed bytes for a resource.
    ///
    /// Active elements observe the new generation and reload the resource, and
    /// stale sized-image requests are not reused after their elements release them.
    pub fn invalidate_image_resource(&mut self, resource: &AssetLocation) {
        let previous = self.image_resource_generation(resource);
        self.image_resource_generations
            .insert(resource.clone(), previous.wrapping_add(1));

        if let Some(preload) = self.take_asset::<crate::ResourceImageLoader>(resource)
            && let Some(Ok(image)) = preload.get()
        {
            self.drop_image(image, None);
        }
        drop(
            self.take_asset::<crate::CompressedImageLoader>(&CompressedImageSource::new(
                resource.clone(),
                previous,
            )),
        );
    }

    /// Removes an asset cache entry and transfers its load ownership to the caller.
    ///
    /// Element-owned assets remain registered while at least one live element lease references
    /// the same key.
    pub fn take_asset<A: Asset>(&mut self, source: &A::Source) -> Option<AssetLease<A::Output>> {
        let asset_id = (TypeId::of::<A>(), hash(source));
        if A::RETENTION == AssetRetentionPolicy::ElementOwned
            && self
                .asset_entries
                .get(&asset_id)
                .and_then(|entry| entry.downcast_ref::<OwnedAssetEntry<A::Output>>())
                .is_some_and(|entry| entry.pin_count() != 0)
        {
            if let Some(entry) = self
                .asset_entries
                .get_mut(&asset_id)
                .and_then(|entry| entry.downcast_mut::<OwnedAssetEntry<A::Output>>())
            {
                entry.retire_when_unpinned = true;
            }
            return self.cached_asset_lease::<A>(source);
        }

        self.idle_sized_images.remove(asset_id);
        if residency::is_image_asset(asset_id.0) {
            self.image_residency.needs_scan = true;
        }
        self.asset_entries
            .remove(&asset_id)
            .and_then(|entry| entry.downcast::<OwnedAssetEntry<A::Output>>().ok())
            .map(|entry| (*entry).into_lease())
    }

    /// Returns an explicit ownership lease for an asset load.
    ///
    /// Multiple calls share one cache-owned load. Dropping the final cache or lease owner cancels
    /// pending work. Completed transient assets leave the App cache while explicit leases retain
    /// their result.
    pub fn fetch_asset<A: Asset>(&mut self, source: &A::Source) -> AssetLease<A::Output> {
        self.asset_entry::<A>(source).lease()
    }

    /// Starts loading resource images into GPUI's global image asset cache.
    pub fn preload_image_resources(
        &mut self,
        sources: impl IntoIterator<Item = AssetLocation>,
    ) -> Vec<AssetLease<Result<Arc<RenderImage>, ImageCacheError>>> {
        sources
            .into_iter()
            .map(|source| self.fetch_asset::<crate::ResourceImageLoader>(&source))
            .collect()
    }

    /// Starts loading compressed image bytes for bounds-aware decoding.
    ///
    /// Returned leases explicitly retain pending work and completed bytes. The App cache drops its
    /// own transient ownership when each load settles.
    pub fn preload_compressed_image_resources(
        &mut self,
        sources: impl IntoIterator<Item = AssetLocation>,
    ) -> Vec<CompressedImagePreload> {
        sources
            .into_iter()
            .map(|resource| {
                let generation = self.image_resource_generation(&resource);
                self.fetch_asset::<crate::CompressedImageLoader>(&CompressedImageSource::new(
                    resource, generation,
                ))
            })
            .collect()
    }

    /// Removes the App cache ownership for compressed image bytes.
    pub fn remove_compressed_image_resource(
        &mut self,
        source: &AssetLocation,
    ) -> Option<CompressedImagePreload> {
        let generation = self.image_resource_generation(source);
        self.take_asset::<crate::CompressedImageLoader>(&CompressedImageSource::new(
            source.clone(),
            generation,
        ))
    }

    /// Builds the opaque target-size image source GPUI uses for bounds-aware resource decoding.
    pub fn image_render_request(
        &self,
        source: AssetLocation,
        logical_size: Size<Pixels>,
        scale_factor: f32,
        object_fit: ObjectFit,
    ) -> Option<ImageRenderRequest> {
        let generation = self.image_resource_generation(&source);
        crate::image_size_for_bounds(logical_size, scale_factor).map(|target| {
            ImageRenderRequest::new(source, target, scale_factor, object_fit, generation)
        })
    }

    /// Starts decoding a resource image for a previously computed GPUI target-size source.
    pub fn preload_sized_image(&mut self, target_source: ImageRenderRequest) -> SizedImagePreload {
        self.fetch_asset::<crate::SizedImageLoader>(&target_source)
    }

    /// Starts decoding resource images to a concrete target size in GPUI's global image asset cache.
    pub fn preload_sized_images(
        &mut self,
        sources: impl IntoIterator<Item = AssetLocation>,
        logical_size: Size<Pixels>,
        scale_factor: f32,
        object_fit: ObjectFit,
    ) -> Vec<SizedImagePreload> {
        let mut preloads = Vec::new();
        for resource in sources {
            let Some(target_source) =
                self.image_render_request(resource, logical_size, scale_factor, object_fit)
            else {
                continue;
            };
            preloads.push(self.preload_sized_image(target_source));
        }
        preloads
    }

    /// Removes the App cache ownership for a target-size image processing.
    pub fn remove_image_render_request(
        &mut self,
        target_source: &ImageRenderRequest,
    ) -> Option<SizedImagePreload> {
        self.take_asset::<crate::SizedImageLoader>(target_source)
    }

    /// Removes the App cache ownership for a target-size image processing.
    pub fn remove_sized_image(
        &mut self,
        source: &AssetLocation,
        logical_size: Size<Pixels>,
        scale_factor: f32,
        object_fit: ObjectFit,
    ) -> Option<SizedImagePreload> {
        let target_source =
            self.image_render_request(source.clone(), logical_size, scale_factor, object_fit)?;
        self.remove_image_render_request(&target_source)
    }

    /// Retires a target-size image request and drops its completed render image from window atlases.
    ///
    /// Active element owners take precedence over explicit cache removal: their GPU resource stays
    /// drawable until the final element releases the request.
    pub fn retire_image_render_request(
        &mut self,
        target_source: &ImageRenderRequest,
        current_window: Option<&mut Window>,
    ) -> Option<SizedImagePreload> {
        let asset_id = (TypeId::of::<crate::SizedImageLoader>(), hash(target_source));
        let has_element_pins = self
            .asset_entries
            .get(&asset_id)
            .and_then(|entry| {
                entry.downcast_ref::<OwnedAssetEntry<Result<Arc<RenderImage>, ImageCacheError>>>()
            })
            .is_some_and(|entry| entry.pin_count() != 0);
        let preload = self.remove_image_render_request(target_source)?;

        if !has_element_pins {
            if let Some(Ok(image)) = preload.get() {
                self.drop_image(image, current_window);
            }
            drop_image_asset_retained(asset_id.1);
        }

        Some(preload)
    }

    /// Retires a target-size image request and drops its completed render image from window atlases.
    pub fn retire_sized_image(
        &mut self,
        source: &AssetLocation,
        logical_size: Size<Pixels>,
        scale_factor: f32,
        object_fit: ObjectFit,
        current_window: Option<&mut Window>,
    ) -> Option<SizedImagePreload> {
        let target_source =
            self.image_render_request(source.clone(), logical_size, scale_factor, object_fit)?;
        self.retire_image_render_request(&target_source, current_window)
    }

    /// Retires an image's window-side lookup state and GPU atlas allocations.
    pub fn drop_image(&mut self, image: Arc<RenderImage>, current_window: Option<&mut Window>) {
        for window in self.windows.values_mut().flatten() {
            _ = window.drop_image(image.clone());
        }
        if let Some(window) = current_window {
            _ = window.drop_image(image);
        }
    }

    /// Returns the image pipeline configuration used by newly rendered image elements.
    pub fn image_pipeline_config(&self) -> ImagePipelineConfig {
        self.image_pipeline_config
    }
}
