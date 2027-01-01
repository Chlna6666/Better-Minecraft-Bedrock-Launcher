use crate::{AtlasTextureId, ScaledPixels};
use std::{iter::Peekable, ops::Range, slice};

use super::{
    DrawOrder, MonochromeSprite, MonochromeSpriteSampling, PaintBackdropBlur, PaintBlur,
    PaintRendererExtension, PaintSurface, Path, PolychromeSprite, PrimitiveKind, Quad, Shadow,
    Underline,
};

// The draw order and kind are an exact total-order key. Empty streams sort
// after every real u32 draw order. Updating only the consumed head also avoids
// repeatedly traversing the other immutable primitive segments.
const EMPTY_BATCH_KEY: u64 = u64::MAX;
const KINDS: [PrimitiveKind; 10] = [
    PrimitiveKind::Shadow, PrimitiveKind::Quad, PrimitiveKind::Path,
    PrimitiveKind::Underline, PrimitiveKind::MonochromeSprite,
    PrimitiveKind::PolychromeSprite, PrimitiveKind::Surface,
    PrimitiveKind::BackdropBlur, PrimitiveKind::Blur,
    PrimitiveKind::RendererExtension,
];

#[inline]
fn batch_key(order: DrawOrder, kind: PrimitiveKind) -> u64 {
    (u64::from(order) << 8) | kind as u64
}

#[inline]
fn front_key(order: Option<DrawOrder>, kind: PrimitiveKind) -> u64 {
    order.map_or(EMPTY_BATCH_KEY, |order| batch_key(order, kind))
}

pub(super) struct BatchFronts {
    keys: [u64; KINDS.len()],
}
impl BatchFronts {
    fn new(keys: [u64; KINDS.len()]) -> Self { Self { keys } }

    // Reusing ten packed heads is cheaper than peeking every typed stream.
    #[inline]
    fn first_two(&self) -> (u64, u64) {
        let mut first = EMPTY_BATCH_KEY;
        let mut second = EMPTY_BATCH_KEY;
        for key in self.keys {
            if key < first {
                second = first;
                first = key;
            } else if key < second {
                second = key;
            }
        }
        (first, second)
    }
}

pub(super) struct BatchIterator<'a> {
    pub(super) fronts: Option<BatchFronts>,
    pub(super) shadows_iter: super::primitive_stream::Cursor<'a, Shadow>,
    pub(super) quads_iter: super::primitive_stream::Cursor<'a, Quad>,
    pub(super) paths: &'a [Path<ScaledPixels>],
    pub(super) paths_start: usize,
    pub(super) paths_iter: Peekable<slice::Iter<'a, Path<ScaledPixels>>>,
    pub(super) underlines: &'a [Underline],
    pub(super) underlines_start: usize,
    pub(super) underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    pub(super) monochrome_sprites_iter: super::primitive_stream::Cursor<'a, MonochromeSprite>,
    pub(super) polychrome_sprites_iter: super::primitive_stream::Cursor<'a, PolychromeSprite>,
    pub(super) surfaces: &'a [PaintSurface],
    pub(super) surfaces_start: usize,
    pub(super) surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
    pub(super) backdrop_blurs: &'a [PaintBackdropBlur],
    pub(super) backdrop_blurs_start: usize,
    pub(super) backdrop_blurs_iter: Peekable<slice::Iter<'a, PaintBackdropBlur>>,
    pub(super) blurs: &'a [PaintBlur],
    pub(super) blurs_start: usize,
    pub(super) blurs_iter: Peekable<slice::Iter<'a, PaintBlur>>,
    pub(super) renderer_extensions: &'a [PaintRendererExtension],
    pub(super) renderer_extensions_start: usize,
    pub(super) renderer_extensions_iter: Peekable<slice::Iter<'a, PaintRendererExtension>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch<'a>;

    #[rustversion::attr(since(1.101), optimize(speed))]
    fn next(&mut self) -> Option<Self::Item> {
        let fronts = self.fronts.get_or_insert_with(|| BatchFronts::new([
            front_key(self.shadows_iter.peek().map(|s| s.order), PrimitiveKind::Shadow),
            front_key(self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            front_key(self.paths_iter.peek().map(|q| q.order), PrimitiveKind::Path),
            front_key(self.underlines_iter.peek().map(|u| u.order), PrimitiveKind::Underline),
            front_key(self.monochrome_sprites_iter.peek().map(|s| s.order), PrimitiveKind::MonochromeSprite),
            front_key(self.polychrome_sprites_iter.peek().map(|s| s.order), PrimitiveKind::PolychromeSprite),
            front_key(self.surfaces_iter.peek().map(|s| s.order), PrimitiveKind::Surface),
            front_key(self.backdrop_blurs_iter.peek().map(|b| b.order), PrimitiveKind::BackdropBlur),
            front_key(self.blurs_iter.peek().map(|b| b.order), PrimitiveKind::Blur),
            front_key(self.renderer_extensions_iter.peek().map(|e| e.order), PrimitiveKind::RendererExtension),
        ]));
        let (first, max_order_and_kind) = fronts.first_two();
        if first == EMPTY_BATCH_KEY {
            return None;
        }
        let batch_kind = KINDS[(first & 0xff) as usize];
        let batch = match batch_kind {
            PrimitiveKind::Shadow => {
                let start = self.shadows_iter.position();
                let shadows = self.shadows_iter.remaining();
                let count = shadows
                    .partition_point(|shadow| batch_key(shadow.order, batch_kind) < max_order_and_kind);
                debug_assert!(
                    count > 0,
                    "selected Shadow precedes the next batch candidate"
                );
                self.shadows_iter.advance(count);
                Some(PrimitiveBatch::Shadows {
                    #[cfg(any(test, all(target_os = "macos", any(feature = "macos-blade", not(feature = "nova-gfx-metal")))))]
                    shadows: &shadows[..count],
                    range: start..start + count,
                })
            }
            PrimitiveKind::Quad => {
                let start = self.quads_iter.position();
                let quads = self.quads_iter.remaining();
                let count =
                    quads.partition_point(|quad| batch_key(quad.order, batch_kind) < max_order_and_kind);
                debug_assert!(count > 0, "selected Quad precedes the next batch candidate");
                self.quads_iter.advance(count);
                Some(PrimitiveBatch::Quads {
                    quads: &quads[..count],
                    range: start..start + count,
                })
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| batch_key(path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(&self.paths[paths_start..paths_end]))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| batch_key(underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(
                    &self.underlines[underlines_start..underlines_end],
                ))
            }
            PrimitiveKind::MonochromeSprite => {
                let start = self.monochrome_sprites_iter.position();
                let sprites = self.monochrome_sprites_iter.remaining();
                let texture_id = sprites[0].tile.texture_id;
                let sampling = sprites[0].sampling();
                let count = sprites.iter().take_while(|sprite| {
                    batch_key(sprite.order, batch_kind) < max_order_and_kind
                        && sprite.tile.texture_id == texture_id
                        && sprite.sampling() == sampling
                }).count();
                debug_assert!(count > 0);
                self.monochrome_sprites_iter.advance(count);
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    sampling,
                    #[cfg(any(test, all(target_os = "macos", any(feature = "macos-blade", not(feature = "nova-gfx-metal")))))]
                    sprites: &sprites[..count],
                    range: start..start + count,
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let start = self.polychrome_sprites_iter.position();
                let sprites = self.polychrome_sprites_iter.remaining();
                let texture_id = sprites[0].tile.texture_id;
                let count = sprites.iter().take_while(|sprite| {
                    batch_key(sprite.order, batch_kind) < max_order_and_kind
                        && sprite.tile.texture_id == texture_id
                }).count();
                debug_assert!(count > 0);
                self.polychrome_sprites_iter.advance(count);
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    #[cfg(any(test, all(target_os = "macos", any(feature = "macos-blade", not(feature = "nova-gfx-metal")))))]
                    sprites: &sprites[..count],
                    range: start..start + count,
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| batch_key(surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(
                    &self.surfaces[surfaces_start..surfaces_end],
                ))
            }
            PrimitiveKind::BackdropBlur => {
                let blurs_start = self.backdrop_blurs_start;
                let mut blurs_end = blurs_start + 1;
                self.backdrop_blurs_iter.next();
                while self
                    .backdrop_blurs_iter
                    .next_if(|blur| batch_key(blur.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    blurs_end += 1;
                }
                self.backdrop_blurs_start = blurs_end;
                Some(PrimitiveBatch::BackdropBlurs(
                    &self.backdrop_blurs[blurs_start..blurs_end],
                ))
            }
            PrimitiveKind::Blur => {
                let blurs_start = self.blurs_start;
                let mut blurs_end = blurs_start + 1;
                self.blurs_iter.next();
                while self
                    .blurs_iter
                    .next_if(|blur| batch_key(blur.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    blurs_end += 1;
                }
                self.blurs_start = blurs_end;
                Some(PrimitiveBatch::Blurs(&self.blurs[blurs_start..blurs_end]))
            }
            PrimitiveKind::RendererExtension => {
                let start = self.renderer_extensions_start;
                let mut end = start + 1;
                self.renderer_extensions_iter.next();
                while self
                    .renderer_extensions_iter
                    .next_if(|extension| batch_key(extension.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    end += 1;
                }
                self.renderer_extensions_start = end;
                Some(PrimitiveBatch::RendererExtensions(
                    &self.renderer_extensions[start..end],
                ))
            }
        };
        let next_order = match batch_kind {
            PrimitiveKind::Shadow => self.shadows_iter.peek().map(|p| p.order),
            PrimitiveKind::Quad => self.quads_iter.peek().map(|p| p.order),
            PrimitiveKind::Path => self.paths_iter.peek().map(|p| p.order),
            PrimitiveKind::Underline => self.underlines_iter.peek().map(|p| p.order),
            PrimitiveKind::MonochromeSprite => self.monochrome_sprites_iter.peek().map(|p| p.order),
            PrimitiveKind::PolychromeSprite => self.polychrome_sprites_iter.peek().map(|p| p.order),
            PrimitiveKind::Surface => self.surfaces_iter.peek().map(|p| p.order),
            PrimitiveKind::BackdropBlur => self.backdrop_blurs_iter.peek().map(|p| p.order),
            PrimitiveKind::Blur => self.blurs_iter.peek().map(|p| p.order),
            PrimitiveKind::RendererExtension => self.renderer_extensions_iter.peek().map(|p| p.order),
        };
        fronts.keys[batch_kind as usize] = front_key(next_order, batch_kind);
        batch
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveBatch<'a> {
    Shadows {
        #[cfg(any(test, all(target_os = "macos", any(feature = "macos-blade", not(feature = "nova-gfx-metal")))))]
        shadows: &'a [Shadow],
        range: Range<usize>,
    },
    Quads {
        quads: &'a [Quad],
        range: Range<usize>,
    },
    Paths(&'a [Path<ScaledPixels>]),
    Underlines(&'a [Underline]),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        sampling: MonochromeSpriteSampling,
        #[cfg(any(test, all(target_os = "macos", any(feature = "macos-blade", not(feature = "nova-gfx-metal")))))]
        sprites: &'a [MonochromeSprite],
        range: Range<usize>,
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        #[cfg(any(test, all(target_os = "macos", any(feature = "macos-blade", not(feature = "nova-gfx-metal")))))]
        sprites: &'a [PolychromeSprite],
        range: Range<usize>,
    },
    Surfaces(&'a [PaintSurface]),
    BackdropBlurs(&'a [PaintBackdropBlur]),
    Blurs(&'a [PaintBlur]),
    RendererExtensions(&'a [PaintRendererExtension]),
}

#[cfg(test)]
mod frontier_tests {
    use super::*;

    #[test]
    fn cached_fronts_match_sorted_reference_with_empty_and_max_order() {
        // Every candidate update represents the consumed stream advancing or
        // exhausting. Real maximum draw orders precede absent heads.
        let mut seed = 0x8ea12cb51f0d344au64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as u32
        };
        for _ in 0..2048 {
            let mut keys = KINDS.map(|kind| {
                let order = random() % 16;
                front_key((order != 0).then_some(if order == 1 { u32::MAX } else { order }), kind)
            });
            let mut fronts = BatchFronts::new(keys);
            for _ in 0..32 {
                let mut sorted = keys;
                sorted.sort_unstable();
                assert_eq!(fronts.first_two(), (sorted[0], sorted[1]));
                if sorted[0] == EMPTY_BATCH_KEY { break; }
                let kind = KINDS[(sorted[0] & 0xff) as usize];
                let old = (sorted[0] >> 8) as u32;
                let next = (random() % 4 != 0).then(|| old.saturating_add(random() % 4));
                let replacement = front_key(next, kind);
                keys[kind as usize] = replacement;
                fronts.keys[kind as usize] = replacement;
            }
        }
        for (index, kind) in KINDS.into_iter().enumerate() {
            assert_eq!(kind as usize, index);
            assert!(front_key(Some(u32::MAX), kind) < EMPTY_BATCH_KEY);
        }
    }

    #[test]
    fn segmented_real_quads_preserve_draw_order_and_maximum_order() {
        use crate::scene::Scene;
        let mut scene = Scene::default();
        let mut source = Scene::default();
        for order in [1, 2, 2, 5, u32::MAX] {
            source.quads.push(Quad { order, ..Quad::default() });
        }
        source.quads.finish();
        scene.quads.share(&source.quads, 0..3);
        scene.quads.share(&source.quads, 3..5);
        scene.quads.finish();
        for order in [0, 2, 3, u32::MAX] {
            scene.shadows.push(Shadow { order, ..Shadow::default() });
        }
        scene.shadows.finish();
        let mut actual = Vec::new();
        for batch in scene.batches() {
            match batch {
                PrimitiveBatch::Quads { quads, .. } =>
                    actual.extend(quads.iter().map(|quad| (quad.order, PrimitiveKind::Quad))),
                PrimitiveBatch::Shadows { shadows, .. } =>
                    actual.extend(shadows.iter().map(|shadow| (shadow.order, PrimitiveKind::Shadow))),
                _ => panic!("unexpected primitive in two-stream fixture"),
            }
        }
        let mut expected = [1, 2, 2, 5, u32::MAX].into_iter()
            .map(|order| (order, PrimitiveKind::Quad))
            .chain([0, 2, 3, u32::MAX].into_iter().map(|order| (order, PrimitiveKind::Shadow)))
            .collect::<Vec<_>>();
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }
}
