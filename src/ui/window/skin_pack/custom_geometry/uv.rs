use serde_json::Value;

use super::super::color::Face;
use super::json::{array2, array4};

#[derive(Clone, Copy)]
pub(super) struct GeometryTextureRegion {
    pub(super) u: f32,
    pub(super) v: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    quarter_turns: u8,
}

impl GeometryTextureRegion {
    pub(super) fn grid_size(self) -> [f32; 2] {
        if self.quarter_turns % 2 == 1 {
            [self.height, self.width]
        } else {
            [self.width, self.height]
        }
    }

    pub(super) fn sample(self, u: f32, v: f32) -> [f32; 2] {
        // Face-local coordinates increase right/down. To rotate the texture
        // clockwise, invert that rotation when mapping into the atlas.
        let [u, v] = match self.quarter_turns {
            1 => [v, 1. - u],
            2 => [1. - u, 1. - v],
            3 => [1. - v, u],
            _ => [u, v],
        };
        [self.u + u * self.width, self.v + v * self.height]
    }
}

#[derive(Clone, Copy)]
pub(super) struct CubeUvRegions {
    top: Option<GeometryTextureRegion>,
    bottom: Option<GeometryTextureRegion>,
    right: Option<GeometryTextureRegion>,
    front: Option<GeometryTextureRegion>,
    left: Option<GeometryTextureRegion>,
    back: Option<GeometryTextureRegion>,
}

impl CubeUvRegions {
    pub(super) fn region(self, face: Face, mirror: bool) -> Option<GeometryTextureRegion> {
        let source = match (face, mirror) {
            (Face::Right, true) => Face::Left,
            (Face::Left, true) => Face::Right,
            _ => face,
        };
        let mut region = match source {
            Face::Top => self.top,
            Face::Bottom => self.bottom,
            Face::Right => self.right,
            Face::Front => self.front,
            Face::Left => self.left,
            Face::Back => self.back,
        }?;
        if mirror {
            region.u += region.width;
            region.width = -region.width;
        }
        Some(region)
    }
}

pub(super) fn cube_uv_regions(uv: &Value, size: [f32; 3]) -> Option<CubeUvRegions> {
    if let Some([u, v]) = array2(Some(uv)) {
        // Box UVs use the cuboid net even when one dimension is zero: e.g. a
        // zero-width tail fin has its east/west rectangles at v + depth.
        // The other dimension offsets still apply and the two sides need not
        // have identical textures. Do not substitute a rectangle at (u, v).
        let [width, height, depth] = size.map(box_texture_units);
        return Some(box_regions(u, v, width, height, depth));
    }

    let object = uv.as_object()?;
    Some(CubeUvRegions {
        top: face_region_from_object(object, &["up", "top"], Face::Top, size),
        bottom: face_region_from_object(object, &["down", "bottom"], Face::Bottom, size),
        right: face_region_from_object(object, &["east", "right"], Face::Right, size),
        front: face_region_from_object(object, &["north", "front"], Face::Front, size),
        left: face_region_from_object(object, &["west", "left"], Face::Left, size),
        back: face_region_from_object(object, &["south", "back"], Face::Back, size),
    })
}

fn box_regions(u: f32, v: f32, width: f32, height: f32, depth: f32) -> CubeUvRegions {
    CubeUvRegions {
        top: Some(GeometryTextureRegion {
            u: u + depth,
            v,
            width,
            height: depth,
            quarter_turns: 0,
        }),
        bottom: Some(GeometryTextureRegion {
            u: u + depth + width,
            v,
            width,
            height: depth,
            quarter_turns: 0,
        }),
        right: Some(GeometryTextureRegion {
            u,
            v: v + depth,
            width: depth,
            height,
            quarter_turns: 0,
        }),
        front: Some(GeometryTextureRegion {
            u: u + depth,
            v: v + depth,
            width,
            height,
            quarter_turns: 0,
        }),
        left: Some(GeometryTextureRegion {
            u: u + depth + width,
            v: v + depth,
            width: depth,
            height,
            quarter_turns: 0,
        }),
        back: Some(GeometryTextureRegion {
            u: u + depth * 2.0 + width,
            v: v + depth,
            width,
            height,
            quarter_turns: 0,
        }),
    }
}

fn face_region_from_object(
    object: &serde_json::Map<String, Value>,
    keys: &[&str],
    face: Face,
    size: [f32; 3],
) -> Option<GeometryTextureRegion> {
    let value = keys.iter().find_map(|key| object.get(*key))?;
    if let Some([u, v, width, height]) = array4(Some(value)) {
        return Some(GeometryTextureRegion {
            u,
            v,
            width,
            height,
            quarter_turns: 0,
        });
    }

    let uv = value.get("uv").and_then(|value| array2(Some(value)))?;
    let uv_size = value
        .get("uv_size")
        .and_then(|value| array2(Some(value)))
        .unwrap_or_else(|| default_face_uv_size(face, size));
    let degrees = value
        .get("uv_rotation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if degrees % 90 != 0 {
        return None;
    }
    Some(GeometryTextureRegion {
        u: uv[0],
        v: uv[1],
        width: uv_size[0],
        height: uv_size[1],
        quarter_turns: (degrees.rem_euclid(360) / 90) as u8,
    })
}

fn default_face_uv_size(face: Face, size: [f32; 3]) -> [f32; 2] {
    match face {
        Face::Front | Face::Back => [size[0].abs(), size[1].abs()],
        Face::Left | Face::Right => [size[2].abs(), size[1].abs()],
        Face::Top | Face::Bottom => [size[0].abs(), size[2].abs()],
    }
}

fn box_texture_units(value: f32) -> f32 {
    // Bedrock box mapping quantizes dimensions down to whole atlas units
    // (the geometry itself retains its fractional size).
    (f64::from(value.abs()) + 1.0e-7).floor() as f32
}

pub(super) fn texture_grid_count(value: f32, preview_scale: u32) -> u32 {
    let base = value.abs().ceil().max(1.0) as u32;
    base.saturating_mul(preview_scale.max(1)).max(1)
}
