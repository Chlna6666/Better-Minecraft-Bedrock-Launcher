use super::*;
use std::sync::Arc;

fn cached_layer(epoch: u64) -> CachedLayerSceneEncoding {
    CachedLayerSceneEncoding {
        source: Arc::new(crate::Scene::default()),
        id: crate::RetainedChunkId::fresh(0),
        atlas_placement_generation: 0,
        quads: Some(Arc::new(vec![7; PACKED_QUAD_BYTES])),
        quad_hash: 17,
        mono_sprites: Some(Arc::new(vec![0; PACKED_MONO_SPRITE_BYTES])),
        mono_sprite_hash: 23,
        mono_atlas_tiles: Arc::new(Vec::new()),
        batches: Vec::new(),
        quad_count: 1,
        mono_sprite_count: 1,
        last_used_epoch: epoch,
    }
}

#[test]
fn native_layer_epoch_retirement_preserves_in_flight_bytes() {
    let mut cache = RetainedChunkCache::default();
    cache.begin_frame();
    let layer = cached_layer(cache.frame_epoch);
    let quad = Arc::clone(layer.quads.as_ref().unwrap());
    let glyph = Arc::clone(layer.mono_sprites.as_ref().unwrap());
    let weak_quad = Arc::downgrade(&quad);
    let weak_glyph = Arc::downgrade(&glyph);
    cache.layer_scene_encodings.insert(1, layer);
    cache.begin_frame();
    cache.prune_retained_chunks();
    assert!(cache.layer_scene_encodings.is_empty());
    assert!(weak_quad.upgrade().is_some());
    assert!(weak_glyph.upgrade().is_some());
    drop(quad);
    drop(glyph);
    assert!(weak_quad.upgrade().is_none());
    assert!(weak_glyph.upgrade().is_none());
}

#[test]
fn frame_epoch_wrap_retires_native_layer_encodings() {
    let mut cache = RetainedChunkCache { frame_epoch: u64::MAX, ..Default::default() };
    cache.layer_scene_encodings.insert(1, cached_layer(u64::MAX));
    cache.begin_frame();
    assert_eq!(cache.frame_epoch, 1);
    assert!(cache.layer_scene_encodings.is_empty());
}
