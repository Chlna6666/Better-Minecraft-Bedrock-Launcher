use super::atlas_encoding::encode_padded_atlas_upload;
use super::*;
use crate::size;

fn expected_upload(
    source: &[u8],
    width: usize,
    height: usize,
    padding: usize,
    texture_kind: AtlasTextureKind,
) -> Vec<u8> {
    let upload_width = width + padding * 2;
    let upload_height = height + padding * 2;
    let mut expected =
        Vec::with_capacity(upload_width * upload_height * atlas_bytes_per_pixel(texture_kind));
    for upload_y in 0..upload_height {
        let source_y = upload_y.saturating_sub(padding).min(height - 1);
        for upload_x in 0..upload_width {
            let source_x = upload_x.saturating_sub(padding).min(width - 1);
            append_expected_pixel(
                &mut expected,
                source,
                source_y * width + source_x,
                texture_kind,
            );
        }
    }
    expected
}

fn append_expected_pixel(
    expected: &mut Vec<u8>,
    source: &[u8],
    source_pixel: usize,
    texture_kind: AtlasTextureKind,
) {
    if texture_kind == AtlasTextureKind::Monochrome {
        expected.push(source[source_pixel]);
        return;
    }
    let index = source_pixel * 4;
    let pixel = &source[index..index + 4];
    let output = match texture_kind {
        AtlasTextureKind::Bgra => [pixel[0], pixel[1], pixel[2], pixel[3]],
        AtlasTextureKind::Rgba => [pixel[2], pixel[1], pixel[0], pixel[3]],
        AtlasTextureKind::Subpixel => {
            let alpha = u16::from(pixel[3]);
            let channel = |value| u8::try_from(u16::from(value) * alpha / 255).unwrap_or(u8::MAX);
            [channel(pixel[2]), channel(pixel[1]), channel(pixel[0]), 255]
        }
        AtlasTextureKind::Monochrome => unreachable!(),
    };
    expected.extend_from_slice(&output);
}

#[test]
fn atlas_padding_replicates_converted_edge_pixels() {
    for (width, height) in [(1, 1), (2, 3), (7, 4), (15, 3), (16, 3), (17, 3), (33, 7), (257, 19)] {
        for padding in [0, 1, 2] {
            for texture_kind in [
                AtlasTextureKind::Monochrome,
                AtlasTextureKind::Bgra,
                AtlasTextureKind::Rgba,
                AtlasTextureKind::Subpixel,
            ] {
                let source_bytes_per_pixel =
                    usize::from(texture_kind != AtlasTextureKind::Monochrome) * 3 + 1;
                let source = (0..width * height * source_bytes_per_pixel)
                    .map(|index| u8::try_from(index % 251).expect("modulo 251 must fit u8"))
                    .collect::<Vec<_>>();
                let mut destination = vec![
                    0;
                    (width + padding * 2)
                        * (height + padding * 2)
                        * atlas_bytes_per_pixel(texture_kind)
                ];
                encode_padded_atlas_upload(
                    &mut destination,
                    size(
                        DevicePixels(i32::try_from(width).expect("test width must fit i32")),
                        DevicePixels(i32::try_from(height).expect("test height must fit i32")),
                    ),
                    &source,
                    texture_kind,
                    u32::try_from(padding).expect("test padding must fit u32"),
                )
                .expect("valid atlas upload must encode");

                assert_eq!(
                    destination,
                    expected_upload(&source, width, height, padding, texture_kind)
                );
            }
        }
    }
}


#[test]
#[ignore = "manual shared atlas CPU kernel timing"]
fn atlas_one_pixel_gutter_timing() {
    use std::{hint::black_box, time::Instant};
    for (side, repeats) in [(16usize, 1024usize), (256, 128), (1024, 16)] {
        let row_bytes = side * 4;
        let stride = row_bytes + 8;
        let source: Vec<_> = (0..side * row_bytes).map(|i| (i * 31 + 17) as u8).collect();
        let extent = size(DevicePixels(side as i32), DevicePixels(side as i32));
        let mut older = vec![0; stride * (side + 2)];
        let mut newer = older.clone();
        let reference = |out: &mut [u8]| {
            crate::copy_rgba_to_bgra_rows(
                black_box(&source), &mut out[stride + 4..], row_bytes, stride, side,
            ).unwrap();
            for row in out[stride..].chunks_exact_mut(stride).take(side) {
                row.copy_within(4..8, 0);
                row.copy_within(row_bytes..row_bytes + 4, row_bytes + 4);
            }
            out.copy_within(stride..stride * 2, 0);
            out.copy_within(stride * side..stride * (side + 1), stride * (side + 1));
        };
        let candidate = |out: &mut [u8]| {
            encode_padded_atlas_upload(
                out, extent, black_box(&source), AtlasTextureKind::Rgba, 1,
            ).unwrap();
        };
        reference(&mut older);
        candidate(&mut newer);
        assert_eq!(older, newer);
        let mut timings = [Vec::new(), Vec::new()];
        for i in 0..24 {
            for mode in [i % 2, 1 - i % 2] {
                let now = Instant::now();
                if mode == 0 {
                    for _ in 0..repeats { reference(black_box(&mut older)); }
                } else {
                    for _ in 0..repeats { candidate(black_box(&mut newer)); }
                }
                timings[mode].push(now.elapsed().as_secs_f64() * 1e6 / repeats as f64);
            }
        }
        for v in &mut timings { v.sort_by(f64::total_cmp); }
        eprintln!("atlas-gutter side={side} p50_us={:.3}->{:.3} p95_us={:.3}->{:.3}",
            timings[0][11], timings[1][11], timings[0][22], timings[1][22]);
    }
}
