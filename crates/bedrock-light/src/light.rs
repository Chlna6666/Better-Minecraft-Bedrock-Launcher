//! Bounded two-channel voxel light propagation; independent of world storage and GPU APIs.

/// Validated emission and attenuation packed into one byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LightCell(u8);

impl LightCell {
    /// Non-emitting, fully transparent cell.
    pub const AIR: Self = Self(0);
    /// Non-emitting cell blocking all incoming light.
    pub const OPAQUE: Self = Self(0xf0);
    /// Block-emitted light on the 0..=15 scale.
    #[must_use]
    pub const fn emission(self) -> u8 {
        self.0 & 15
    }
    /// Attenuation on the 0..=15 scale; 15 blocks incoming light.
    #[must_use]
    pub const fn attenuation(self) -> u8 {
        self.0 >> 4
    }
    /// Creates a cell on the 0..=15 emission/attenuation scale.
    #[must_use]
    pub fn new(emission: u8, attenuation: u8) -> Option<Self> {
        (emission <= 15 && attenuation <= 15).then_some(Self((attenuation << 4) | emission))
    }
}

/// Invalid light volume dimensions or input length.
#[derive(Debug, thiserror::Error)]
#[error("light volume must contain 1..=4194304 cells with matching input length")]
pub struct LightError;

/// Immutable sky (high nibble) and block (low nibble) light in a finite voxel volume.
///
/// Index order is X + size.X * (Y + size.Y * Z). The caller must include the complete
/// vertical columns and at least 15 cells of horizontal halo for an authoritative
/// interior result. Unknown world cells should be opaque, rather than inventing sky.
#[derive(Clone, Debug)]
pub struct LightVolume {
    size: [u32; 3],
    levels: Box<[u8]>,
}

impl LightVolume {
    /// Propagates light with six-neighbor attenuation. Only straight downward full
    /// skylight can remain at 15 through transparent cells. No world data is written.
    /// Re-solving a changed bounded region removes stale light as well as adding it.
    ///
    /// # Errors
    /// Returns [`LightError`] for empty, overflowing, oversized or mismatched input.
    pub fn solve(size: [u32; 3], cells: &[LightCell], has_sky: bool) -> Result<Self, LightError> {
        let count = size
            .into_iter()
            .try_fold(1usize, |n, s| n.checked_mul(s as usize))
            .ok_or(LightError)?;
        if size.contains(&0) || count > 4_194_304 || count != cells.len() {
            return Err(LightError);
        }
        let mut levels = cells.iter().map(|cell| cell.emission()).collect::<Vec<_>>();
        let mut buckets = Buckets::default();
        // Empty and opaque terrain both emit zero. Skip entire groups with
        // no propagating light, retaining the source order within each bucket.
        for (group, row) in levels.chunks(16).enumerate() {
            if let Ok(bytes) = <[u8; 16]>::try_from(row)
                && u128::from_ne_bytes(bytes) & u128::from_ne_bytes([0x0e; 16]) == 0
            {
                continue;
            }
            for (x, &level) in row.iter().enumerate() {
                if level > 1 {
                    buckets[level as usize].push((group * 16 + x) as u32);
                }
            }
        }
        spread::<0>(size, cells, &mut levels, &mut buckets);
        if has_sky {
            seed_sky(size, cells, &mut levels, &mut buckets);
            spread::<4>(size, cells, &mut levels, &mut buckets);
        }
        Ok(Self {
            size,
            levels: levels.into_boxed_slice(),
        })
    }

    /// Packed sky/block level for a cell, or `None` outside the volume.
    #[must_use]
    pub fn packed_at(&self, position: [u32; 3]) -> Option<u8> {
        if position.iter().zip(self.size).any(|(&p, n)| p >= n) {
            return None;
        }
        Some(self.levels[index(self.size, position)])
    }

    /// Packed light bytes in X/Y/Z order described on [`LightVolume`].
    #[must_use]
    pub fn levels(&self) -> &[u8] {
        &self.levels
    }
}

fn index(size: [u32; 3], p: [u32; 3]) -> usize {
    ((p[2] * size[1] + p[1]) * size[0] + p[0]) as usize
}

type Buckets = [Vec<u32>; 16];

/// Direct sky fills a vertical run at level 15. Only its bottom and the
/// portions bordering a shorter run can improve another cell. Flooding the
/// interior of every sunlit air column would enqueue most of a tall world.
fn seed_sky(size: [u32; 3], cells: &[LightCell], levels: &mut [u8], buckets: &mut Buckets) {
    let [width, height, depth] = size.map(|n| n as usize);
    let stride = width * height;
    let mut bottoms = vec![0usize; width * depth];
    for z in 0..depth {
        // Pass through unbroken rows in contiguous order. At the first
        // obstruction switch back to the independent per-column frontier.
        let mut top = height;
        while top > 0 {
            let start = z * stride + (top - 1) * width;
            let row = &cells[start..start + width];
            if row.iter().fold(0, |bits, cell| bits | cell.0) & 0xf0 != 0 {
                break;
            }
            for level in &mut levels[start..start + width] {
                *level |= 0xf0;
            }
            top -= 1;
        }
        for x in 0..width {
            let base = z * stride + x;
            for y in (0..top).rev() {
                let i = base + y * width;
                let attenuation = cells[i].attenuation();
                if attenuation != 0 {
                    bottoms[z * width + x] = y + 1;
                    let sky = 15 - attenuation;
                    levels[i] |= sky << 4;
                    if sky > 1 {
                        buckets[sky as usize].push(i as u32);
                    }
                    break;
                }
                levels[i] |= 0xf0;
            }
        }
    }
    for z in 0..depth {
        for x in 0..width {
            let column = z * width + x;
            let mut end = 0;
            if x > 0 {
                end = end.max(bottoms[column - 1]);
            }
            if x + 1 < width {
                end = end.max(bottoms[column + 1]);
            }
            if z > 0 {
                end = end.max(bottoms[column - width]);
            }
            if z + 1 < depth {
                end = end.max(bottoms[column + width]);
            }
            for y in bottoms[column]..end {
                buckets[15].push((z * stride + y * width + x) as u32);
            }
        }
    }
}

fn spread<const SHIFT: u8>(
    size: [u32; 3],
    cells: &[LightCell],
    levels: &mut [u8],
    buckets: &mut Buckets,
) {
    let [width, height, _] = size;
    let stride = width * height;
    for level in (2u8..=15).rev() {
        while let Some(i) = buckets[level as usize].pop() {
            if (levels[i as usize] >> SHIFT) & 15 != level {
                continue;
            }
            // All vertical full-sky runs were filled by seed_sky. Every
            // remaining edge costs at least one, for both light channels.
            let mut visit = |n: u32| {
                let dst = &mut levels[n as usize];
                let current = (*dst >> SHIFT) & 15;
                if current >= level - 1 {
                    return;
                }
                let candidate = level.saturating_sub(cells[n as usize].attenuation().max(1));
                if candidate > current {
                    *dst = (*dst & !(15 << SHIFT)) | (candidate << SHIFT);
                    if candidate > 1 {
                        buckets[candidate as usize].push(n);
                    }
                }
            };
            let x = i % width;
            let y = i / width % height;
            if x > 0 {
                visit(i - 1);
            }
            if x + 1 < width {
                visit(i + 1);
            }
            if y > 0 {
                visit(i - width);
            }
            if y + 1 < height {
                visit(i + width);
            }
            if i >= stride {
                visit(i - stride);
            }
            if i + stride < cells.len() as u32 {
                visit(i + stride);
            }
        }
    }
}

#[cfg(test)]
#[path = "light_tests.rs"]
mod tests;
