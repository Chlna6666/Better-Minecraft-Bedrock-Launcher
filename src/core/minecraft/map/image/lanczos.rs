//! Separable Lanczos3 for level/map image conversion. Each worker owns complete output rows.
use image::{
    RgbaImage,
    imageops::{self, FilterType},
};
use rayon::prelude::*;

const SUPPORT: f32 = 3.0;
const MAX_AXIS: u32 = 16_384;
const PARALLEL_WORK: u64 = 65_536;

struct Taps {
    start: usize,
    weights: Box<[f32]>,
}

fn taps(source: u32, output: u32) -> Vec<Taps> {
    let ratio = source as f32 / output as f32;
    let stretch = ratio.max(1.0);
    let support = SUPPORT * stretch;
    let sinc = |x: f32| {
        if x == 0.0 {
            1.0
        } else {
            let radians = x * std::f32::consts::PI;
            radians.sin() / radians
        }
    };
    (0..output)
        .map(|index| {
            let center = (index as f32 + 0.5) * ratio;
            let start = ((center - support).floor() as usize).min(source as usize - 1);
            let end = ((center + support).ceil() as usize).clamp(start + 1, source as usize);
            let center = center - 0.5;
            let mut sum = 0.0;
            let mut weights: Box<[_]> = (start..end)
                .map(|index| {
                    let x = (index as f32 - center) / stretch;
                    let wt = if x.abs() < SUPPORT {
                        sinc(x) * sinc(x / SUPPORT)
                    } else {
                        0.0
                    };
                    sum += wt;
                    wt
                })
                .collect();
            weights.iter_mut().for_each(|wt| *wt /= sum);
            Taps { start, weights }
        })
        .collect()
}

#[derive(Clone, Copy)]
enum RowKernel {
    Scalar,
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    Avx2,
}

impl RowKernel {
    fn detect(stride: usize) -> Self {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if stride >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            return Self::Avx2;
        }
        let _ = stride;
        Self::Scalar
    }

    fn run(self, raw: &[u8], row: &mut [f32], taps: &Taps) {
        match self {
            Self::Scalar => vertical_scalar(raw, row, taps),
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Self::Avx2 => {
                // SAFETY: the private variant is selected only after CPU+OS feature detection.
                #[allow(unsafe_code)]
                unsafe {
                    x86::vertical_avx2(raw, row, taps)
                }
            }
        }
    }
}

/// Match image 0.25.9's vertical-then-horizontal f32 order without materializing its full
/// intermediate image. Reordering taps, fusing multiply/add or rounding the first pass changes
/// RGBA bytes, so keep the per-channel order identical in every execution mode.
pub(super) fn resize(source: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let (sw, sh) = source.dimensions();
    if [sw, sh, width, height]
        .into_iter()
        .any(|size| size == 0 || size > MAX_AXIS)
    {
        return imageops::resize(source, width, height, FilterType::Lanczos3);
    }
    let stride = sw as usize * 4;
    let work = (u64::from(sw) + u64::from(width)) * u64::from(height);
    resize_rows(
        source,
        width,
        height,
        RowKernel::detect(stride),
        work >= PARALLEL_WORK,
    )
}

fn resize_rows(
    source: &RgbaImage,
    width: u32,
    height: u32,
    kernel: RowKernel,
    parallel: bool,
) -> RgbaImage {
    let stride = source.width() as usize * 4;
    let output_stride = width as usize * 4;
    let horizontal = taps(source.width(), width);
    let vertical = taps(source.height(), height);
    let mut out = vec![0; output_stride * height as usize];
    let apply = |scratch: &mut Vec<f32>, (y, dst): (usize, &mut [u8])| {
        kernel.run(source.as_raw(), scratch, &vertical[y]);
        for (pixel, tap) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&horizontal) {
            let mut channels = [0.0; 4];
            let start = tap.start * 4;
            let end = start + tap.weights.len() * 4;
            for (src, &weight) in scratch[start..end]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(&tap.weights)
            {
                for (channel, &sample) in channels.iter_mut().zip(src) {
                    *channel += sample * weight;
                }
            }
            *pixel = channels.map(|v| v.clamp(0.0, 255.0).round() as u8);
        }
    };
    if parallel && height > 1 && rayon::current_num_threads() > 1 {
        out.par_chunks_exact_mut(output_stride)
            .enumerate()
            .with_min_len(4)
            .for_each_init(|| vec![0.0; stride], apply);
    } else {
        let mut row = vec![0.0; stride];
        for pair in out.chunks_exact_mut(output_stride).enumerate() {
            apply(&mut row, pair);
        }
    }
    let mut out = RgbaImage::from_raw(width, height, out).expect("exact output layout");
    let space = source.color_space();
    out.set_rgb_primaries(space.primaries);
    out.set_transfer_function(space.transfer);
    out
}

fn vertical_scalar(raw: &[u8], out: &mut [f32], taps: &Taps) {
    let stride = out.len();
    let start = taps.start * stride;
    let end = start + taps.weights.len() * stride;
    out.fill(0.0);
    for (row, &weight) in raw[start..end].chunks_exact(stride).zip(&taps.weights) {
        for (dst, &src) in out.iter_mut().zip(row) {
            *dst += f32::from(src) * weight;
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[allow(unsafe_code)]
mod x86 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn vertical_avx2(raw: &[u8], out: &mut [f32], taps: &super::Taps) {
        let stride = out.len();
        let start = taps.start * stride;
        let end = start + taps.weights.len() * stride;
        out.fill(0.0);
        for (row, &weight) in raw[start..end].chunks_exact(stride).zip(&taps.weights) {
            let w = _mm256_set1_ps(weight);
            let mut destination = out.chunks_exact_mut(8);
            let mut source = row.chunks_exact(8);
            for (dst, bytes) in destination.by_ref().zip(source.by_ref()) {
                // SAFETY: each iteration holds exactly 8 bytes and 8 f32s. These loads and the
                // store do not require aligned memory and the output row is owned by this job.
                unsafe {
                    let packed = _mm_loadl_epi64(bytes.as_ptr().cast());
                    let converted = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(packed));
                    let previous = _mm256_loadu_ps(dst.as_ptr());
                    _mm256_storeu_ps(
                        dst.as_mut_ptr(),
                        _mm256_add_ps(previous, _mm256_mul_ps(converted, w)),
                    );
                }
            }
            for (dst, &byte) in destination
                .into_remainder()
                .iter_mut()
                .zip(source.remainder())
            {
                *dst += f32::from(byte) * weight;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thread_counts_and_scalar_are_byte_exact_to_reference() {
        let src = RgbaImage::from_fn(319, 173, |x, y| {
            image::Rgba([
                (x.wrapping_mul(131) ^ y.wrapping_mul(109)) as u8,
                (x.wrapping_mul(23) ^ y.wrapping_mul(227)) as u8,
                (x.wrapping_mul(7) ^ y.wrapping_mul(61)) as u8,
                (x.wrapping_mul(33) ^ y.wrapping_mul(49)) as u8,
            ])
        });
        for (w, h) in [(1, 1), (5, 117), (481, 163), (204, 199), (src.width(), 23)] {
            let old = imageops::resize(&src, w, h, FilterType::Lanczos3);
            for threads in [1, 4] {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .unwrap();
                for kernel in [
                    RowKernel::Scalar,
                    RowKernel::detect(src.width() as usize * 4),
                ] {
                    assert_eq!(pool.install(|| resize_rows(&src, w, h, kernel, true)), old);
                }
            }
        }
    }
}
