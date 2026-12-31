use super::*;
use image::Delay;

fn varied_pixels() -> RgbaImage {
    RgbaImage::from_fn(9, 7, |x, y| {
        Rgba([
            (x * 23 + y * 7) as u8,
            (y * 31 + x * 3) as u8,
            (x * 11 + y * 17) as u8,
            ((x + y) * 15) as u8,
        ])
    })
}

#[test]
fn pooled_resize_preserves_bgra_pixels_and_sequence() {
    for dimension in [2, 6] {
        let frame = AnimatedFrame::from_bgra_bytes(
            7,
            size(3.into(), 3.into()),
            [201, 93, 17, 255].repeat(9),
        );
        let target = ImageRenderSize::new(dimension, dimension).unwrap();
        let resized = bgra_frame(frame, target).unwrap();
        assert_eq!(resized.sequence(), 7);
        assert_eq!(resized.size(), target.size());
        assert_eq!(
            resized.bytes(),
            [201, 93, 17, 255].repeat((dimension * dimension) as usize)
        );
    }
}

#[test]
fn pooled_resize_rejects_incomplete_source_pixels() {
    let frame = AnimatedFrame::from_bgra_bytes(0, size(3.into(), 3.into()), vec![0; 35]);
    assert!(bgra_frame(frame, ImageRenderSize::new(2, 2).unwrap()).is_err());
}

#[test]
fn direct_bgra_lanczos_matches_channel_conversion_path() {
    let rgba = varied_pixels();
    let source = ImageRenderSize::new(rgba.width(), rgba.height()).unwrap();
    let bgra = AnimatedFrame::from_rgba_image(0, rgba.clone());
    for (width, height) in [(9, 7), (3, 2), (17, 11)] {
        let target = ImageRenderSize::new(width, height).unwrap();
        let (reference, reference_path) = resize_rgba_frame(rgba.clone(), target, "test").unwrap();
        let reference = AnimatedFrame::from_rgba_image(0, reference);
        let (actual, actual_path) =
            resize_bgra_bytes(bgra.bytes().to_vec(), source, target, "test").unwrap();
        assert_eq!(actual.bytes(), reference.bytes());
        assert_eq!(actual.pixel_format(), ImagePixelFormat::Bgra8);
        assert_eq!(actual.size(), reference.size());
        assert_eq!(actual_path, reference_path);
    }
}

#[test]
fn fused_rgba_sampling_preserves_pixels_sequence_and_delay() {
    let pixels = varied_pixels();
    let delay = Delay::from_numer_denom_ms(1000, 60);
    for (width, height) in [(9, 7), (3, 2), (17, 11)] {
        let frame = Frame::from_parts(pixels.clone(), 3, 5, delay);
        let target = ImageRenderSize::new(width, height).unwrap();
        let reference =
            bgra_frame(
                AnimatedFrame::from_rgba_frame_as_bgra(42, frame.clone()),
                target,
            )
            .unwrap();
        let actual = rgba_frame(42, frame, target).unwrap();
        assert_eq!(actual.bytes(), reference.bytes());
        assert_eq!(actual.size(), reference.size());
        assert_eq!(actual.sequence(), reference.sequence());
        assert_eq!(actual.delay().numer_denom_ms(), delay.numer_denom_ms());
        assert_eq!(actual.pixel_format(), ImagePixelFormat::Bgra8);
    }
}

#[test]
fn direct_bgra_resize_rejects_incomplete_pixels() {
    let source = ImageRenderSize::new(3, 3).unwrap();
    assert!(resize_bgra_bytes(vec![0; 35], source, source, "test").is_err());
}

#[test]
fn fused_rgba_sampling_rejects_empty_source() {
    let frame = Frame::new(RgbaImage::new(0, 0));
    assert!(rgba_frame(0, frame, ImageRenderSize::new(2, 2).unwrap()).is_err());
}

#[test]
fn mapped_frame_samples_preserve_coordinates_channel_order_and_empty_targets() {
    for (source_w, source_h) in [(1, 1), (1, 9), (11, 1), (9, 7), (31, 17)] {
        let source = RgbaImage::from_fn(source_w, source_h, |x, y| {
            Rgba([
                (17 * x + y) as u8,
                (5 * x + y * 7) as u8,
                (x + 31 * y) as u8,
                (3 * x + y) as u8,
            ])
        });
        for (w, h) in [(0, 1), (1, 0), (1, 1), (1, 13), (17, 1), (5, 11), (37, 29)] {
            for swap in [false, true] {
                let target = ImageRenderSize {
                    width: w,
                    height: h,
                };
                let mut expected = Vec::new();
                for y in 0..h {
                    for x in 0..w {
                        let mut pixel = source
                            .get_pixel(scaled_axis(x, source_w, w), scaled_axis(y, source_h, h))
                            .0;
                        if swap {
                            pixel.swap(0, 2);
                        }
                        expected.extend(pixel);
                    }
                }
                let mut actual = vec![0; expected.len()];
                sample_4byte_rows(
                    source.as_raw(),
                    size(source_w, source_h),
                    &mut actual,
                    target,
                    swap,
                );
                assert_eq!(actual, expected);
            }
        }
    }
}
