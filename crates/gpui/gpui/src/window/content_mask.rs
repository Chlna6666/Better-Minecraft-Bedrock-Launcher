use crate::{Bounds, Corners, Pixels, ScaledPixels};
use std::fmt::Debug;

/// Indicates which region of the window is visible. Content falling outside of this mask will not be
/// rendered. Corner radii describe an axis-aligned rounded rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct ContentMask<P: Clone + Debug + Default + PartialEq> {
    /// The bounds
    pub bounds: Bounds<P>,
    /// Bounds associated with `corner_radii`.
    pub corner_bounds: Bounds<P>,
    /// The corner radii of the visible region.
    pub corner_radii: Corners<P>,
}

impl<P: Clone + Debug + Default + PartialEq> ContentMask<P> {
    /// Creates a rectangular content mask.
    pub fn new(bounds: Bounds<P>) -> Self {
        Self {
            bounds,
            corner_bounds: Bounds::default(),
            corner_radii: Corners::default(),
        }
    }
}

impl ContentMask<Pixels> {
    /// Scale the content mask's pixel units by the given scaling factor.
    pub fn scale(&self, factor: f32) -> ContentMask<ScaledPixels> {
        ContentMask {
            bounds: self.bounds.scale(factor),
            corner_bounds: self.corner_bounds.scale(factor),
            corner_radii: self.corner_radii.scale(factor),
        }
    }

    /// Intersect the content mask with the given content mask.
    pub fn intersect(&self, other: &Self) -> Self {
        let bounds = self.bounds.intersect(&other.bounds);
        let rounded = if self.corner_radii == Corners::default() {
            other
        } else if other.corner_radii == Corners::default() {
            self
        } else {
            // A rectangular viewport can shorten an ancestor's scissor without
            // moving its rounded corners. Prefer the tighter clip as before,
            // but not if none of its corners touch the surviving rectangle.
            let (preferred, alternate) = if bounds == self.bounds {
                (self, other)
            } else {
                (other, self)
            };
            if !preferred.corners_touch(bounds) && alternate.corners_touch(bounds) {
                alternate
            } else {
                preferred
            }
        };
        ContentMask {
            bounds,
            corner_bounds: rounded.corner_bounds,
            corner_radii: rounded.corner_radii,
        }
    }

    // A corner can only clip pixels within its radius-sized corner square.
    fn corners_touch(&self, visible: Bounds<Pixels>) -> bool {
        let left = visible.left() - self.corner_bounds.left();
        let right = self.corner_bounds.right() - visible.right();
        let top = visible.top() - self.corner_bounds.top();
        let bottom = self.corner_bounds.bottom() - visible.bottom();
        let r = self.corner_radii;
        left.max(top) < r.top_left
            || right.max(top) < r.top_right
            || left.max(bottom) < r.bottom_left
            || right.max(bottom) < r.bottom_right
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bounds, point, px, size};

    #[test]
    fn scale_preserves_rounded_clip_geometry() {
        let mask = ContentMask {
            bounds: bounds(point(px(2.0), px(3.0)), size(px(20.0), px(10.0))),
            corner_bounds: bounds(point(px(2.0), px(3.0)), size(px(20.0), px(10.0))),
            corner_radii: Corners::from(px(4.0)),
        };

        let scaled = mask.scale(1.5);

        assert_eq!(scaled.bounds.origin.x, ScaledPixels(3.0));
        assert_eq!(scaled.bounds.origin.y, ScaledPixels(4.5));
        assert_eq!(scaled.corner_bounds.origin.x, ScaledPixels(3.0));
        assert_eq!(scaled.corner_radii.top_left, ScaledPixels(6.0));
        assert_eq!(scaled.corner_radii.bottom_right, ScaledPixels(6.0));
    }

    #[test]
    fn intersection_keeps_radii_of_tighter_mask() {
        let outer = ContentMask {
            bounds: bounds(point(px(0.0), px(0.0)), size(px(100.0), px(100.0))),
            corner_bounds: bounds(point(px(0.0), px(0.0)), size(px(100.0), px(100.0))),
            corner_radii: Corners::from(px(12.0)),
        };
        let inner = ContentMask {
            bounds: bounds(point(px(20.0), px(20.0)), size(px(40.0), px(40.0))),
            corner_bounds: bounds(point(px(20.0), px(20.0)), size(px(40.0), px(40.0))),
            corner_radii: Corners::from(px(8.0)),
        };

        assert_eq!(outer.intersect(&inner), inner);
    }

    fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> ContentMask<Pixels> {
        let bounds = bounds(point(px(x), px(y)), size(px(w), px(h)));
        ContentMask {
            bounds,
            corner_bounds: bounds,
            corner_radii: Corners::from(px(r)),
        }
    }

    #[test]
    fn rectangular_viewport_preserves_visible_nested_corners() {
        let card = rounded(0., 0., 220., 68., 12.);
        let image = rounded(18., 10., 48., 48., 8.);
        // Viewport clips top, bottom, left, right and two edges simultaneously.
        for viewport in [
            rounded(0., 26., 220., 100., 0.),
            rounded(0., -56., 220., 100., 0.),
            rounded(32., 0., 220., 68., 0.),
            rounded(-168., 0., 220., 68., 0.),
            rounded(32., 26., 220., 100., 0.),
        ] {
            let ancestor = card.intersect(&viewport);
            let expected = ContentMask {
                bounds: image.bounds.intersect(&viewport.bounds),
                ..image
            };
            assert_eq!(image.intersect(&ancestor), expected);
            assert_eq!(ancestor.intersect(&image), expected);
        }
    }

    #[test]
    fn partially_clipped_child_preserves_active_outer_corner() {
        let outer = rounded(0., 0., 100., 100., 16.);
        let child = rounded(-20., -20., 100., 100., 4.);
        let result = child.intersect(&outer);
        assert_eq!(result.corner_bounds, outer.corner_bounds);
        assert_eq!(result.corner_radii, outer.corner_radii);
    }

    #[test]
    fn partial_scroll_keeps_fractional_geometry_at_device_scale() {
        let card = rounded(0., 0., 250., 68., 12.);
        let image = rounded(18.25, 10.5, 48., 48., 8.);
        let viewport = ContentMask::new(bounds(point(px(0.), px(26.25)), size(px(250.), px(100.))));
        let visible = image.intersect(&card.intersect(&viewport));
        for scale in [1., 1.25, 1.5, 2.] {
            let scaled = visible.scale(scale);
            assert_eq!(
                scaled.bounds,
                image.bounds.intersect(&viewport.bounds).scale(scale)
            );
            assert_eq!(scaled.corner_bounds, image.bounds.scale(scale));
            assert_eq!(scaled.corner_radii, image.corner_radii.scale(scale));
        }
    }
}
