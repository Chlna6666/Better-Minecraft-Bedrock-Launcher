//! Player inventory thumbnails: actual pack resources, never texture-file names as stack IDs.
use super::prelude::*;
mod art;
use art::SIZE;
use bedrock_block_model::ObjTextureResolver as Resolver;
use std::hash::{Hash, Hasher};

const QUICK: &[&str] = &[
    "stone",
    "dirt",
    "torch",
    "diamond",
    "iron_ingot",
    "gold_ingot",
    "diamond_sword",
    "diamond_pickaxe",
    "bow",
    "arrow",
    "shield",
    "elytra",
    "firework_rocket",
    "totem_of_undying",
    "enchanted_golden_apple",
    "ender_pearl",
    "undyed_shulker_box",
    "water_bucket",
    "lava_bucket",
    "barrier",
    "command_block",
    "structure_block",
];

type IconPixels = Result<Arc<RenderImage>, ImageCacheError>;
type RasterKey = (SharedString, u8);
#[derive(Default)]
struct RasterCache {
    values: std::collections::HashMap<RasterKey, IconPixels>,
    order: std::collections::VecDeque<RasterKey>,
}
struct IconResources {
    index: Resolver,
    rasters: Mutex<RasterCache>,
}
impl std::ops::Deref for IconResources {
    type Target = Resolver;
    fn deref(&self) -> &Resolver {
        &self.index
    }
}
#[derive(Default)]
pub(super) struct PlayerCatalog {
    generation: u64,
    resolver: Option<Arc<IconResources>>,
    pub(super) quick: Vec<ItemIcon>,
}

impl PlayerCatalog {
    pub(super) fn icon(&self, id: &str) -> Option<ItemIcon> {
        let name = id.trim().strip_prefix("minecraft:").unwrap_or(id.trim());
        if name.is_empty()
            || name.len() > 128
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return None;
        }
        Some(ItemIcon {
            generation: self.generation,
            variant: 0,
            id: format!("minecraft:{name}").into(),
            resolver: self.resolver.clone()?,
        })
    }
}

pub(super) fn load_item_catalog(instance: &Path) -> PlayerCatalog {
    let resolver = Arc::new(IconResources {
        index: art::open(instance),
        rasters: Mutex::default(),
    });
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut catalog = PlayerCatalog {
        generation: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        resolver: Some(resolver),
        quick: Vec::new(),
    };
    catalog.quick = QUICK
        .iter()
        .filter_map(|id| catalog.icon(id))
        .filter(|icon| art::plan(&icon.resolver, &icon.id, icon.variant).is_some())
        .collect();
    catalog
}

#[derive(Clone)]
pub(super) struct ItemIcon {
    generation: u64,
    variant: u8,
    pub(super) id: SharedString,
    resolver: Arc<IconResources>,
}
impl Hash for ItemIcon {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // The same logical ID from two instances must never share a thumbnail.
        self.generation.hash(state);
        self.id.hash(state);
        self.variant.hash(state);
    }
}

impl ItemIcon {
    pub(super) fn with_damage(mut self, damage: Option<i32>) -> Self {
        // These legacy stack IDs use Damage as a variant. Tool durability must not fragment the cache.
        if matches!(
            self.id.as_ref(),
            "minecraft:bucket" | "minecraft:shulker_box"
        ) {
            self.variant = damage.and_then(|v| u8::try_from(v).ok()).unwrap_or(0);
        }
        self
    }

    pub(super) fn element(self, muted: Hsla) -> Img {
        img(move |window: &mut Window, cx: &mut App| {
            if let Some(cached) = self
                .resolver
                .rasters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values
                .get(&(self.id.clone(), self.variant))
                .cloned()
            {
                return Some(cached);
            }
            window.use_asset::<IconAsset>(&self, cx)
        })
        .object_fit(ObjectFit::Contain)
        .with_fallback(move || {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(crate::ui::components::icon::themed_icon(
                    lucide_gpui::icon!(package),
                    20.,
                    muted,
                ))
                .into_any_element()
        })
    }

    fn pixels(&self) -> anyhow::Result<::image::RgbaImage> {
        art::pixels(&self.resolver, &self.id, self.variant)
    }
}

struct IconAsset;
impl gpui::Asset for IconAsset {
    type Source = ItemIcon;
    type Output = IconPixels;
    const RETENTION: gpui::AssetRetentionPolicy = gpui::AssetRetentionPolicy::TransientAfterReady;
    fn load(
        source: Self::Source,
        _cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            let resources = source.resolver.clone();
            let key = (source.id.clone(), source.variant);
            let result = crate::tasks::runtime::blocking::run_io(move || -> anyhow::Result<_> {
                let p = source.pixels()?;
                Ok(Arc::new(RenderImage::from_raw_pixels(
                    SIZE,
                    SIZE,
                    ImagePixelFormat::Rgba8,
                    p.into_raw(),
                )?))
            })
            .await
            .map_err(|e| ImageCacheError::Asset(e.into()))
            .and_then(|r| r.map_err(ImageCacheError::from));
            // Share pending work through GPUI, but keep ready images AND missing results
            // bounded and owned by the open catalog, not permanently by the application.
            let mut cache = resources.rasters.lock().unwrap_or_else(|e| e.into_inner());
            if !cache.values.contains_key(&key) {
                if cache.order.len() >= 256
                    && let Some(old) = cache.order.pop_front()
                {
                    cache.values.remove(&old);
                }
                cache.order.push_back(key.clone());
                cache.values.insert(key, result.clone());
            }
            result
        }
    }
}

#[cfg(test)]
mod tests;
