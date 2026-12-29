//! Record-aligned updates preserve unchanged resident draw and culling table entries.
use std::{collections::HashMap, ops::Range};

// DX11 updates non-uniform resources once per write. Combine consecutive
// destinations without touching gaps, changing write order, or copying large
// standalone uploads such as the logical slot map.
pub(super) fn coalesce_adjacent<'a>(
    writes: &mut Vec<gfx_core::BufferWrite<'a>>,
    staging: &'a mut Vec<u8>,
) {
    let adjacent = |a: &gfx_core::BufferWrite<'_>, b: &gfx_core::BufferWrite<'_>| {
        a.descriptor.buffer == b.descriptor.buffer
            && a.descriptor.offset.checked_add(a.data.len() as u64) == Some(b.descriptor.offset)
    };
    staging.clear();
    for run in writes.chunk_by(adjacent).filter(|run| run.len() > 1) {
        staging.reserve(run.iter().map(|write| write.data.len()).sum());
        for write in run {
            staging.extend_from_slice(write.data);
        }
    }
    if staging.is_empty() {
        return;
    }

    let mut bytes = staging.as_slice();
    let mut first = 0;
    let mut output = 0;
    while first < writes.len() {
        let mut end = first + 1;
        while end < writes.len() && adjacent(&writes[end - 1], &writes[end]) {
            end += 1;
        }
        let mut write = writes[first];
        if end > first + 1 {
            let last = writes[end - 1];
            let len = (last.descriptor.offset - write.descriptor.offset) as usize + last.data.len();
            (write.data, bytes) = bytes.split_at(len);
        }
        writes[output] = write;
        output += 1;
        first = end;
    }
    debug_assert!(bytes.is_empty());
    writes.truncate(output);
}

#[cfg(test)]
pub(super) fn changed_range(previous: &[u8], next: &[u8], stride: usize) -> Option<Range<usize>> {
    let start = previous
        .chunks_exact(stride)
        .zip(next.chunks_exact(stride))
        .take_while(|(a, b)| a == b)
        .count()
        * stride;
    let mut end = next.len();
    while end > start && previous.get(end - stride..end) == Some(&next[end - stride..end]) {
        end -= stride;
    }
    (start < end).then_some(start..end)
}


/// Move-safe CPU record cache shared by Scene instance rows and GPU culling
/// bounds. Hashes are only a lookup hint: full key equality always determines
/// whether an existing encoded row can be reused.
pub(super) fn encode_cached_records<K: PartialEq, E>(
    current: &[K],
    previous: &[K],
    previous_bytes: &[u8],
    stride: usize,
    output: &mut Vec<u8>,
    fingerprint: impl Fn(&K) -> u64,
    mut encode_range: impl FnMut(Range<usize>, &mut Vec<u8>) -> Result<(), E>,
) -> Result<usize, E> {
    debug_assert!(stride > 0);
    output.clear();
    output.reserve(current.len().max(1).saturating_mul(stride));

    // Fast path: most section updates preserve the ordinal of every draw.
    // Do not allocate a relocation table until a real insertion, removal or
    // nearby reorder indicates that existing rows have shifted positions.
    let mut relocated: Option<(HashMap<u64, usize>, Vec<usize>)> = None;
    let mut dirty_start = None;
    let mut encoded = 0usize;
    for (index, key) in current.iter().enumerate() {
        let start = index * stride;
        let end = start + stride;
        let same_slot = previous.get(index) == Some(key)
            && previous_bytes.get(start..end).is_some();
        let source = if same_slot {
            Some(index)
        } else {
            // Adjacent section insertion/removal shifts records by only a few
            // slots. Check nearby previous locations first, without allocating
            // a map or hashing an entire large scene.
            let nearby = [1isize, -1, 2, -2, 3, -3, 4, -4]
                .into_iter()
                .filter_map(|delta| index.checked_add_signed(delta))
                .find(|&old| {
                    previous.get(old) == Some(key)
                        && previous_bytes
                            .get(old * stride..(old + 1) * stride)
                            .is_some()
                });
            if nearby.is_some() {
                nearby
            } else {
                let shift_hint = current.len() != previous.len()
                    || (index > 0 && previous.get(index - 1) == Some(key))
                    || previous.get(index + 1) == Some(key);
                if shift_hint && relocated.is_none() && !previous.is_empty() {
                    // One allocation for the hash heads and one for the
                    // collision chains; not a Vec allocation for every one of
                    // the thousands of distinct drawn sections.
                    let mut heads = HashMap::<u64, usize>::with_capacity(previous.len());
                    let mut chains = Vec::with_capacity(previous.len());
                    for (old_index, old_key) in previous.iter().enumerate() {
                        let old_start = old_index * stride;
                        let next = if previous_bytes
                            .get(old_start..old_start + stride)
                            .is_some()
                        {
                            heads.insert(fingerprint(old_key), old_index)
                                .unwrap_or(usize::MAX)
                        } else {
                            usize::MAX
                        };
                        chains.push(next);
                    }
                    relocated = Some((heads, chains));
                }
                relocated.as_ref().and_then(|(heads, chains)| {
                    let mut old = *heads.get(&fingerprint(key))?;
                    while old != usize::MAX {
                        if previous.get(old) == Some(key) {
                            return Some(old);
                        }
                        old = chains[old];
                    }
                    None
                })
            }
        };
        if let Some(source) = source {
            if let Some(first) = dirty_start.take() {
                encode_range(first..index, output)?;
                encoded += index - first;
            }
            let old_start = source * stride;
            output.extend_from_slice(&previous_bytes[old_start..old_start + stride]);
        } else if dirty_start.is_none() {
            dirty_start = Some(index);
        }
    }
    if let Some(first) = dirty_start {
        encode_range(first..current.len(), output)?;
        encoded += current.len() - first;
    }
    if current.is_empty() {
        output.resize(stride, 0);
    }
    debug_assert_eq!(output.len(), current.len().max(1) * stride);
    Ok(encoded)
}


/// Returns record-aligned dirty ranges for a batched CPU-to-GPU upload.
///
/// A single changed_range() may upload megabytes of unchanged records between
/// two distant dirty sections. Keep separate islands with a bounded write count,
/// coalescing short clean gaps to limit per-write driver overhead. When the
/// scatter limit is exceeded, preserve the widest clean gaps and merge the
/// remaining islands. This minimizes transfer bytes under the write limit.
///
/// A truncated tail needs no upload: the draw/instance count already limits GPU
/// consumers to the live prefix.
pub(super) fn changed_ranges(
    previous: &[u8],
    next: &[u8],
    stride: usize,
    max_ranges: usize,
    coalesce_gap_records: usize,
) -> Vec<Range<usize>> {
    assert!(stride > 0);
    debug_assert!(next.len().is_multiple_of(stride));
    dirty_record_ranges(
        next.len() / stride,
        stride,
        max_ranges,
        coalesce_gap_records,
        |index| {
            let start = index * stride;
            let end = start + stride;
            previous.get(start..end) != Some(&next[start..end])
        },
    )
}

/// The encoding cache has already identified the exact GPU-visible row identity.
/// Compare those keys (rather than re-reading 144 or 48 bytes per record) to
/// compute upload spans. A relocated row has the same identity but a different
/// ordinal, so it must still be uploaded at the new offset.
///
/// The key must compare every GPU-visible bit, and must have been committed
/// only after the prior write succeeded. The existing bytewise diff remains
/// the fallback for tables without such committed identities.
pub(super) fn changed_ranges_for_keys<K: PartialEq>(
    previous_keys: &[K],
    next_keys: &[K],
    uploaded_bytes: usize,
    stride: usize,
    max_ranges: usize,
    coalesce_gap_records: usize,
) -> Vec<Range<usize>> {
    assert!(stride > 0);
    dirty_record_ranges(
        next_keys.len(),
        stride,
        max_ranges,
        coalesce_gap_records,
        |index| {
            let end = (index + 1) * stride;
            uploaded_bytes < end || previous_keys.get(index) != Some(&next_keys[index])
        },
    )
}

/// Compute byte upload ranges directly from fixed-size u32 record slices.
///
/// This is used for GPU-generated draw mappings (four u32 words per mapping).
/// It avoids allocating two intermediate vectors of comparison keys just to
/// identify dirty records. Returns byte offsets suitable for BufferWrite.
pub(super) fn changed_ranges_for_u32_records(
    previous: &[u32],
    next: &[u32],
    words_per_record: usize,
    max_ranges: usize,
    coalesce_gap_records: usize,
) -> Vec<Range<usize>> {
    assert!(words_per_record > 0);
    assert!(next.len().is_multiple_of(words_per_record));
    let stride = words_per_record
        .checked_mul(std::mem::size_of::<u32>())
        .expect("mapping record stride overflow");
    dirty_record_ranges(
        next.len() / words_per_record,
        stride,
        max_ranges,
        coalesce_gap_records,
        |index| {
            let start = index * words_per_record;
            let end = start + words_per_record;
            previous.get(start..end) != Some(&next[start..end])
        },
    )
}

fn dirty_record_ranges(
    count: usize,
    stride: usize,
    max_ranges: usize,
    coalesce_gap_records: usize,
    mut is_dirty: impl FnMut(usize) -> bool,
) -> Vec<Range<usize>> {
    use std::{cmp::Reverse, collections::BinaryHeap};

    // Keep only the widest clean gaps in a bounded heap as records are scanned.
    // For equally wide gaps, preserve the earlier one.
    let wanted = max_ranges.saturating_sub(1);
    let max_gap = coalesce_gap_records.saturating_mul(stride);
    let mut splits = BinaryHeap::new();
    let mut first = None;
    let mut end = 0;
    for index in 0..count {
        if !is_dirty(index) {
            continue;
        }
        let offset = index * stride;
        if first.is_none() {
            first = Some(offset);
        } else if wanted > 0 && offset - end > max_gap {
            let gap = Reverse((offset - end, Reverse(end), offset));
            if splits.len() < wanted {
                splits.push(gap);
            } else if splits.peek().is_some_and(|smallest| gap < *smallest) {
                *splits.peek_mut().unwrap() = gap;
            }
        }
        end = offset + stride;
    }
    let Some(mut start) = first else { return Vec::new(); };
    let mut splits = splits.into_vec();
    splits.sort_unstable_by_key(|Reverse((_, Reverse(end), _))| *end);
    let mut ranges = Vec::with_capacity(splits.len() + 1);
    for Reverse((_, Reverse(gap_start), gap_end)) in splits {
        ranges.push(start..gap_start);
        start = gap_end;
    }
    ranges.push(start..end);
    ranges
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_uploads_respect_holes_overlaps_and_resource_boundaries() {
        use gfx_core::{BufferId, BufferWrite, BufferWriteDescriptor};
        let write = |id, offset, data: &'static [u8]| BufferWrite {
            descriptor: BufferWriteDescriptor { buffer: BufferId::from_parts(id, 1), offset },
            data,
        };
        let mut bytes = Vec::new();
        let mut writes = vec![
            write(1, 0, &[1, 2]), write(1, 2, &[3]), write(1, 3, &[4]),
            write(1, 5, &[5]), write(2, 6, &[6]), write(2, 6, &[7]), write(2, 7, &[8]),
        ];
        coalesce_adjacent(&mut writes, &mut bytes);
        assert_eq!(writes, [
            write(1, 0, &[1, 2, 3, 4]), write(1, 5, &[5]),
            write(2, 6, &[6]), write(2, 6, &[7, 8]),
        ]);
    }

    #[test]
    fn table_updates_cover_only_changed_records_and_new_tails() {
        let old = [1, 2, 3, 4, 5, 6];
        assert_eq!(changed_range(&old, &[1, 2, 8, 4, 5, 6], 2), Some(2..4));
        assert_eq!(
            changed_range(&old, &[1, 2, 3, 4, 5, 6, 7, 8], 2),
            Some(6..8)
        );
        assert_eq!(changed_range(&old, &old[..4], 2), None);
        assert_eq!(changed_range(&old, &old, 2), None);
        assert_eq!(changed_range(&[], &old, 2), Some(0..6));
    }

    #[test]
    fn sparse_uploads_only_dirty_records_and_keeps_batch_count_bounded() {
        let old = vec![0u8; 64];
        let mut next = old.clone();
        next[8..12].fill(1);
        next[28..32].fill(2);
        next[52..56].fill(3);
        assert_eq!(
            changed_ranges(&old, &next, 4, 8, 0),
            vec![8..12, 28..32, 52..56],
        );
        assert_eq!(
            changed_ranges(&old, &next, 4, 2, 0),
            vec![8..32, 52..56],
            "the widest clean gap is preserved under the write limit",
        );
        assert_eq!(
            changed_ranges(&old, &next, 4, 8, 4),
            vec![8..32, 52..56],
            "short unmodified gaps are coalesced",
        );
        let mut patched = old.clone();
        for range in changed_ranges(&old, &next, 4, 8, 0) {
            patched[range.clone()].copy_from_slice(&next[range]);
        }
        assert_eq!(patched, next);
    }

    #[test]
    fn fragmented_updates_keep_widest_gaps_and_preserve_gpu_contents() {
        let old = vec![0u8; 400];
        let mut next = old.clone();
        for index in [1usize, 3, 5, 50, 52, 90] {
            next[index * 4..index * 4 + 4].fill(7);
        }
        let ranges = changed_ranges(&old, &next, 4, 3, 0);
        assert_eq!(ranges, vec![4..24, 200..212, 360..364]);
        let mut patched = old;
        for range in &ranges {
            patched[range.clone()].copy_from_slice(&next[range.clone()]);
        }
        assert_eq!(patched, next);
    }

    #[test]
    fn merged_ranges_handle_one_write_and_equal_sized_gaps() {
        let mut next = vec![0u8; 256];
        for offset in [8usize, 40, 72, 104, 136] {
            next[offset..offset + 4].fill(1);
        }
        let old = vec![0u8; next.len()];
        assert_eq!(changed_ranges(&old, &next, 4, 1, 0), vec![8..140]);
        // With equal gaps, keep the earliest split deterministically.
        assert_eq!(changed_ranges(&old, &next, 4, 2, 0), vec![8..12, 40..140]);
        assert!(changed_ranges(&old, &old, 4, 2, 0).is_empty());
    }

    #[test]
    fn identity_diff_matches_byte_diff_for_encoded_records() {
        let previous = [1u32, 2, 3, 4, 5, 6, 7, 8];
        let next = [1u32, 2, 20, 4, 5, 60, 7, 8, 9];
        let encode = |values: &[u32]| {
            values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<_>>()
        };
        let old_bytes = encode(&previous);
        let new_bytes = encode(&next);
        let by_bytes = changed_ranges(&old_bytes, &new_bytes, 4, 16, 0);
        let by_keys = changed_ranges_for_keys(&previous, &next, old_bytes.len(), 4, 16, 0);
        assert_eq!(by_keys, by_bytes);
        let mut patched = old_bytes;
        patched.resize(new_bytes.len(), 0);
        for range in &by_keys {
            patched[range.clone()].copy_from_slice(&new_bytes[range.clone()]);
        }
        assert_eq!(patched, new_bytes);

        let relocated = [3u32, 4, 5, 6, 7, 8];
        let relocated_bytes = encode(&relocated);
        let key_ranges = changed_ranges_for_keys(&next, &relocated, patched.len(), 4, 16, 0);
        let byte_ranges = changed_ranges(&patched, &relocated_bytes, 4, 16, 0);
        assert_eq!(key_ranges, byte_ranges);
        assert!(changed_ranges_for_keys(&relocated, &relocated, relocated_bytes.len(), 4, 16, 0).is_empty());
        assert_eq!(changed_ranges_for_keys(&[], &relocated, 0, 4, 16, 0), vec![0..24]);
    }

    #[test]
    fn identity_diff_bounds_driver_writes_and_keeps_truncated_tail_idle() {
        let previous = (0..48u32).collect::<Vec<_>>();
        let mut next = previous.clone();
        next[3] = 100;
        next[18] = 200;
        next[37] = 300;
        assert_eq!(
            changed_ranges_for_keys(&previous, &next, previous.len() * 144, 144, 16, 0),
            vec![432..576, 2592..2736, 5328..5472]
        );
        assert_eq!(
            changed_ranges_for_keys(&previous, &next, previous.len() * 144, 144, 2, 0),
            vec![432..2736, 5328..5472]
        );
        assert!(changed_ranges_for_keys(&previous, &next[..12], previous.len() * 144, 144, 16, 0)
            == vec![432..576]);
        assert_eq!(
            changed_ranges_for_keys(&previous, &next, 0, 144, 16, 0),
            vec![0..next.len()*144]
        );
    }

    #[test]
    fn range_uploads_support_growth_shrink_and_unchanged_data() {
        let old = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        let next = vec![1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        assert_eq!(changed_ranges(&old, &next, 4, 8, 0), vec![8..12]);
        assert!(changed_ranges(&next, &old, 4, 8, 0).is_empty());
        assert!(changed_ranges(&old, &old, 4, 8, 0).is_empty());
        assert_eq!(changed_ranges(&[], &old, 4, 8, 0), vec![0..8]);
    }
    #[test]
    fn direct_u32_dirty_record_ranges_match_grouped_key_comparisons() {
        let old = (0..512u32).collect::<Vec<_>>();
        let mut next = old.clone();
        for index in [0, 8, 155, 408, 511] {
            next[index] ^= 0x100;
        }
        let old_keys = old.chunks_exact(4)
            .map(|x| [x[0], x[1], x[2], x[3]]).collect::<Vec<_>>();
        let next_keys = next.chunks_exact(4)
            .map(|x| [x[0], x[1], x[2], x[3]]).collect::<Vec<_>>();
        assert_eq!(
            changed_ranges_for_u32_records(&old, &next, 4, 12, 2),
            changed_ranges_for_keys(&old_keys, &next_keys, old.len() * 4, 16, 12, 2),
        );
        assert!(changed_ranges_for_u32_records(&old, &old, 4, 12, 2).is_empty());
        assert!(changed_ranges_for_u32_records(&old, &old[..28], 4, 12, 2).is_empty());
    }

}
