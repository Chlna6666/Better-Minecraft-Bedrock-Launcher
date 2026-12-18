use image::{RgbaImage, imageops};

/// Source orientation. Mirrors are applied on the source axes before rotation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Clockwise quarter turns, reduced modulo four.
    pub quarter_turns: u8,
    /// Reflect the west/east axis.
    pub mirror_x: bool,
    /// Reflect the north/south axis.
    pub mirror_z: bool,
}

pub(super) fn apply(mut image: RgbaImage, options: Options) -> RgbaImage {
    let turns = options.quarter_turns % 4;
    if turns % 2 == 0 {
        // A half-turn is the same as reflecting both axes.
        match (
            options.mirror_x ^ (turns == 2),
            options.mirror_z ^ (turns == 2),
        ) {
            (true, true) => imageops::rotate180_in_place(&mut image),
            (true, false) => imageops::flip_horizontal_in_place(&mut image),
            (false, true) => imageops::flip_vertical_in_place(&mut image),
            (false, false) => {}
        }
        return image;
    }
    let (w, h) = image.dimensions();
    let flip_x = options.mirror_x ^ (turns == 3);
    let flip_z = options.mirror_z ^ (turns == 1);
    // Inverse-map the quarter-turn and mirrors together. The source and final
    // output are the only buffers; no whole-image flip is done before rotating.
    RgbaImage::from_fn(h, w, |x, y| {
        *image.get_pixel(
            if flip_x { w - 1 - y } else { y },
            if flip_z { h - 1 - x } else { x },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn rotation_swaps_rectangular_grid_axes_and_pixel_order() {
        let source = RgbaImage::from_fn(2, 3, |x, y| Rgba([(y * 2 + x) as u8, 0, 0, 255]));
        let rotated = apply(
            source.clone(),
            Options {
                quarter_turns: 1,
                ..Options::default()
            },
        );
        assert_eq!(rotated.dimensions(), (3, 2));
        assert_eq!(
            rotated.pixels().map(|pixel| pixel[0]).collect::<Vec<_>>(),
            [4, 2, 0, 5, 3, 1]
        );
        assert_eq!(
            apply(
                rotated,
                Options {
                    quarter_turns: 3,
                    ..Options::default()
                }
            ),
            source
        );
    }

    #[test]
    fn mirrors_precede_rotation_on_the_source_axes() {
        let source = RgbaImage::from_fn(2, 3, |x, y| Rgba([(y * 2 + x) as u8, 0, 0, 255]));
        let transformed = apply(
            source,
            Options {
                quarter_turns: 1,
                mirror_x: true,
                mirror_z: false,
            },
        );
        assert_eq!(
            transformed
                .pixels()
                .map(|pixel| pixel[0])
                .collect::<Vec<_>>(),
            [5, 3, 1, 4, 2, 0]
        );
    }

    #[test]
    fn mirroring_both_axes_matches_a_half_turn() {
        let source = RgbaImage::from_fn(2, 3, |x, y| Rgba([(y * 2 + x) as u8, 0, 0, 255]));
        let mirrored = apply(
            source.clone(),
            Options {
                mirror_x: true,
                mirror_z: true,
                ..Options::default()
            },
        );
        let rotated = apply(
            source,
            Options {
                quarter_turns: 2,
                ..Options::default()
            },
        );
        assert_eq!(mirrored, rotated);
    }

    #[test]
    fn orientation_matches_reference_for_all_rectangular_transforms() {
        let source = RgbaImage::from_fn(11, 7, |x, y| {
            Rgba([x as u8, y as u8, (x * y) as u8, (x + y) as u8])
        });
        for quarter_turns in 0..4 {
            for mirror_x in [false, true] {
                for mirror_z in [false, true] {
                    let mut expected = source.clone();
                    if mirror_x {
                        imageops::flip_horizontal_in_place(&mut expected);
                    }
                    if mirror_z {
                        imageops::flip_vertical_in_place(&mut expected);
                    }
                    let expected = match quarter_turns {
                        1 => imageops::rotate90(&expected),
                        2 => imageops::rotate180(&expected),
                        3 => imageops::rotate270(&expected),
                        _ => expected,
                    };
                    assert_eq!(
                        apply(
                            source.clone(),
                            Options {
                                quarter_turns,
                                mirror_x,
                                mirror_z
                            }
                        ),
                        expected
                    );
                }
            }
        }
    }
}
