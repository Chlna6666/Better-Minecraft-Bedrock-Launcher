pub(super) const MAX_QUADS: usize = 8192;
/// Initial per-frame quad capacity. Grows geometrically up to `MAX_QUADS`.
pub(super) const INITIAL_QUADS: usize = 1024;
pub(super) const MAX_SHADOWS: usize = 4096;
pub(super) const MAX_PATH_VERTICES: usize = 65_535;
pub(super) const INITIAL_PATH_VERTICES: usize = 6;
pub(super) const MAX_PATH_SPRITES: usize = 4096;
pub(super) const MAX_MONO_SPRITES: usize = 8192;
pub(super) const MAX_POLY_SPRITES: usize = 4096;
pub(super) const MAX_UNDERLINES: usize = 4096;
pub(super) const MAX_BACKDROP_BLURS: usize = 1024;
pub(super) const MAX_ANIMATION_BINDINGS: usize = MAX_QUADS
    + MAX_SHADOWS
    + MAX_MONO_SPRITES
    + MAX_POLY_SPRITES
    + MAX_UNDERLINES
    + MAX_BACKDROP_BLURS;
pub(super) const MAX_ANIMATION_VALUES: usize = MAX_ANIMATION_BINDINGS;
// Small non-zero ranges keep every shader binding valid before its first draw.
pub(super) const INITIAL_SHADOWS: usize = 64;
pub(super) const INITIAL_PATH_SPRITES: usize = 64;
pub(super) const INITIAL_MONO_SPRITES: usize = 256;
pub(super) const INITIAL_POLY_SPRITES: usize = 64;
pub(super) const INITIAL_UNDERLINES: usize = 1;
pub(super) const INITIAL_BLUR_PASSES: usize = 2;
pub(super) const INITIAL_BLUR_RECORDS: usize = 1;
pub(super) const INITIAL_ANIMATION_VALUES: usize = 64;
// CPU-visible frame upload buffers are rewritten every frame. Keep one
// buffer/bind-group slot per deferred submission so the CPU can upload the
// next frame without overwriting data still referenced by the GPU queue.
pub(super) const MAX_IN_FLIGHT_SUBMISSIONS: usize = 2;
pub(super) const GLOBAL_UPLOAD_BYTES: usize = 32;
pub(super) const TEXT_RASTER_UPLOAD_BYTES: usize = 32;
// Four bilinear paired offsets + four normalized pair weights + center weight/padding.
// Keeping the Gaussian kernel in the upload buffer removes exp()/normalization from every fragment.
pub(super) const BACKDROP_BLUR_PASS_BYTES: usize = 48;
pub(super) const PACKED_QUAD_BYTES: usize = 192;
pub(super) const PACKED_SHADOW_BYTES: usize = 104;
pub(super) const PACKED_PATH_RASTERIZATION_TRIANGLE_BYTES: usize = 168;
// Capacity and draw offsets count vertices. The storage binding counts triangles.
pub(super) const PACKED_PATH_RASTERIZATION_VERTEX_BYTES: usize =
    PACKED_PATH_RASTERIZATION_TRIANGLE_BYTES / 3;
pub(super) const PACKED_PATH_SPRITE_BYTES: usize = 16;
pub(super) const PACKED_MONO_SPRITE_BYTES: usize = 144;
pub(super) const PACKED_POLY_SPRITE_BYTES: usize = 128;
pub(super) const PACKED_UNDERLINE_BYTES: usize = 96;
pub(super) const PACKED_BACKDROP_BLUR_BYTES: usize = 136;
#[cfg(test)]
pub(super) const PACKED_ANIMATION_BINDING_BYTES: usize = 16;
pub(super) const PACKED_ANIMATION_VALUE_BYTES: usize = 64;
pub(super) const MAX_BACKDROP_BLUR_LEVELS: u8 = 6;
