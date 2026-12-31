use crate::error::{LevelDbError, Result};

pub(crate) const VALUE_TYPE_DELETION: u8 = 0;
pub(crate) const VALUE_TYPE_VALUE: u8 = 1;

pub(crate) fn put_varint32(mut value: u32, out: &mut Vec<u8>) {
    while value >= 0x80 {
        let byte = u8::try_from(value & 0x7f).expect("masked varint32 byte fits in u8");
        out.push(byte | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("final varint32 byte fits in u8"));
}

pub(crate) fn get_varint32(input: &mut &[u8]) -> Result<u32> {
    let mut result = 0_u32;
    for index in 0..5 {
        let Some((&byte, rest)) = input.split_first() else {
            return Err(LevelDbError::corruption("truncated varint32".to_string()));
        };
        *input = rest;
        if index == 4 && byte > 0x0f {
            return Err(LevelDbError::corruption(
                "varint32 overflows u32".to_string(),
            ));
        }
        result |= u32::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Ok(result);
        }
    }
    Err(LevelDbError::corruption("varint32 is too long".to_string()))
}

/// Reads the three varint lengths at the start of a native LevelDB block entry.
///
/// The common case has no continuation bits in any field. Advance the input
/// once and leave all longer or malformed encodings to the original decoder,
/// preserving its error category and cursor consumption.
#[inline]
pub(crate) fn get_block_entry_lengths(
    input: &mut &[u8],
    overflow: [&'static str; 3],
) -> Result<(usize, usize, usize)> {
    if let [shared, non_shared, value_len, rest @ ..] = *input {
        if (*shared | *non_shared | *value_len) < 0x80 {
            *input = rest;
            return Ok((
                usize::from(*shared),
                usize::from(*non_shared),
                usize::from(*value_len),
            ));
        }
    }
    Ok((
        usize::try_from(get_varint32(input)?).map_err(|_| LevelDbError::corruption(overflow[0]))?,
        usize::try_from(get_varint32(input)?).map_err(|_| LevelDbError::corruption(overflow[1]))?,
        usize::try_from(get_varint32(input)?).map_err(|_| LevelDbError::corruption(overflow[2]))?,
    ))
}

pub(crate) fn get_varint64(input: &mut &[u8]) -> Result<u64> {
    let mut result = 0_u64;
    for index in 0..10 {
        let Some((&byte, rest)) = input.split_first() else {
            return Err(LevelDbError::corruption("truncated varint64".to_string()));
        };
        *input = rest;
        if index == 9 && byte > 0x01 {
            return Err(LevelDbError::corruption(
                "varint64 overflows u64".to_string(),
            ));
        }
        result |= u64::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Ok(result);
        }
    }
    Err(LevelDbError::corruption("varint64 is too long".to_string()))
}

pub(crate) fn put_varint64(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        let byte = u8::try_from(value & 0x7f).expect("masked varint64 byte fits in u8");
        out.push(byte | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("final varint64 byte fits in u8"));
}

pub(crate) fn put_length_prefixed_slice(value: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let len = u32::try_from(value.len())
        .map_err(|_| LevelDbError::invalid_argument("slice is too large".to_string()))?;
    put_varint32(len, out);
    out.extend_from_slice(value);
    Ok(())
}

pub(crate) fn get_length_prefixed_slice<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let len = usize::try_from(get_varint32(input)?)
        .map_err(|_| LevelDbError::corruption("length does not fit usize".to_string()))?;
    if input.len() < len {
        return Err(LevelDbError::corruption(
            "truncated length-prefixed slice".to_string(),
        ));
    }
    let (value, rest) = input.split_at(len);
    *input = rest;
    Ok(value)
}

/// Computes CRC32C using the runtime-selected implementation from the `crc32c`
/// crate. On x86/x86_64 this selects SSE4.2 when available and falls back to the
/// portable implementation on older CPUs.
#[inline]
pub(crate) fn crc32c(bytes: &[u8]) -> u32 {
    ::crc32c::crc32c(bytes)
}

/// Computes one LevelDB masked CRC without concatenating the logical chunks.
/// `crc32c_append` keeps the checksum incremental while preserving runtime SIMD
/// dispatch.
pub(crate) fn masked_crc32c(chunks: &[&[u8]]) -> u32 {
    let mut crc = 0_u32;
    for chunk in chunks {
        crc = ::crc32c::crc32c_append(crc, chunk);
    }
    mask_crc(crc)
}

pub(crate) const fn mask_crc(crc: u32) -> u32 {
    crc.rotate_right(15).wrapping_add(0xa282_ead8)
}

#[cfg(test)]
pub(crate) const fn unmask_crc(masked: u32) -> u32 {
    masked.wrapping_sub(0xa282_ead8).rotate_left(15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrips() {
        for value in [0, 1, 127, 128, 16_384, u32::MAX] {
            let mut encoded = Vec::new();
            put_varint32(value, &mut encoded);
            let mut input = encoded.as_slice();
            assert_eq!(get_varint32(&mut input).expect("decode"), value);
            assert!(input.is_empty());
        }
    }

    #[test]
    fn varint32_rejects_overflow_and_truncation() {
        let mut overflow = [0xff, 0xff, 0xff, 0xff, 0x10].as_slice();
        assert!(get_varint32(&mut overflow).is_err());

        let mut truncated = [0x80].as_slice();
        assert!(get_varint32(&mut truncated).is_err());
    }

    #[test]
    fn block_entry_lengths_match_sequential_varint_decoder() {
        const OVERFLOW: [&str; 3] = ["shared overflow", "delta overflow", "value overflow"];
        fn compare(bytes: &[u8]) {
            let mut expected_input = bytes;
            let expected = (|| -> Result<(usize, usize, usize)> {
                Ok((
                    usize::try_from(get_varint32(&mut expected_input)?)
                        .map_err(|_| LevelDbError::corruption(OVERFLOW[0]))?,
                    usize::try_from(get_varint32(&mut expected_input)?)
                        .map_err(|_| LevelDbError::corruption(OVERFLOW[1]))?,
                    usize::try_from(get_varint32(&mut expected_input)?)
                        .map_err(|_| LevelDbError::corruption(OVERFLOW[2]))?,
                ))
            })();
            let mut actual_input = bytes;
            let actual = get_block_entry_lengths(&mut actual_input, OVERFLOW);
            match (expected, actual) {
                (Ok(expected), Ok(actual)) => assert_eq!(expected, actual),
                (Err(expected), Err(actual)) => {
                    assert_eq!(expected.kind(), actual.kind());
                    assert_eq!(expected.to_string(), actual.to_string());
                }
                (expected, actual) => panic!("different result: {expected:?} vs {actual:?}"),
            }
            // Preserve input consumption even for the failing second or third field.
            assert_eq!(expected_input, actual_input);
        }

        for a in [
            0, 1, 127, 128, 255, 16_383, 16_384, 2_097_151, 2_097_152, u32::MAX,
        ] {
            for b in [0, 1, 127, 128, 16_384, u32::MAX] {
                for c in [0, 1, 127, 128, 16_384, u32::MAX] {
                    let mut bytes = Vec::new();
                    put_varint32(a, &mut bytes);
                    put_varint32(b, &mut bytes);
                    put_varint32(c, &mut bytes);
                    for len in 0..=bytes.len() {
                        compare(&bytes[..len]);
                    }
                    bytes.extend_from_slice(&[0xff, 0x80, 1]);
                    compare(&bytes);
                }
            }
        }

        // Noncanonical but accepted encodings, overflow in each field, and
        // random corrupt/truncated inputs must behave exactly as the slow path.
        for bytes in [
            &[0x80, 0, 2, 3][..],
            &[0, 0x80, 0, 3][..],
            &[0, 2, 0x80, 0][..],
            &[0xff, 0xff, 0xff, 0xff, 0x10, 2, 3][..],
            &[0, 0xff, 0xff, 0xff, 0xff, 0x10, 3][..],
            &[0, 2, 0xff, 0xff, 0xff, 0xff, 0x10][..],
        ] {
            compare(bytes);
        }
        let mut state = 0x32ab_8145u32;
        for len in 0..=17 {
            for _ in 0..2048 {
                let mut bytes = [0u8; 17];
                for byte in &mut bytes[..len] {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *byte = (state >> 24) as u8;
                }
                compare(&bytes[..len]);
            }
        }
    }

    #[test]
    fn varint64_roundtrips() {
        for value in [0, 1, 127, 128, 16_384, u64::MAX] {
            let mut encoded = Vec::new();
            put_varint64(value, &mut encoded);
            let mut input = encoded.as_slice();
            assert_eq!(get_varint64(&mut input).expect("decode"), value);
            assert!(input.is_empty());
        }
    }

    #[test]
    fn varint64_rejects_overflow_and_truncation() {
        let mut overflow = [0xff; 10].as_slice();
        assert!(get_varint64(&mut overflow).is_err());

        let mut truncated = [0x80].as_slice();
        assert!(get_varint64(&mut truncated).is_err());
    }

    #[test]
    fn crc32c_matches_castagnoli_check_value() {
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
    }

    #[test]
    fn chunked_crc_matches_contiguous_crc() {
        let chunks: &[&[u8]] = &[b"123", b"456", b"789"];
        assert_eq!(unmask_crc(masked_crc32c(chunks)), crc32c(b"123456789"));
    }

    #[test]
    fn crc_mask_roundtrips() {
        let crc = crc32c(b"abc");
        assert_eq!(unmask_crc(mask_crc(crc)), crc);
    }
}
