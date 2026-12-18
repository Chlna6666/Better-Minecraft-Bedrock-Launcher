//! Device licensing helpers: CLEP challenge generation, SPLicense TLV parsing,
//! and Microsoft BCrypt RSA key blob decoding.

use aes09::cipher::{BlockCipherDecrypt, KeyInit};
use base64::prelude::*;
use rsa::{BoxedUint, PrivateKey};

const MAGIC_LO: u32 = 0x4139_3243;
const MAGIC_HI: u32 = 0x2418_1621;
const MAGIC_HIGH_A: u32 = 0x2418;
const MAGIC_HIGH_B: u32 = 0x1621;
const MAGIC_LOW_A: u32 = 0x4139;
const MAGIC_LOW_B: u32 = 0x3243;

const SIGN_STATE_BLOCK: u32 = 0x12d;

fn mix_1(value: u32) -> u32 {
    MAGIC_LOW_B
        .wrapping_mul((value ^ MAGIC_HI).rotate_right(22))
        .wrapping_sub(value.rotate_right(8))
}

fn mix_2(value: u32) -> u32 {
    MAGIC_LOW_B.wrapping_mul(value.rotate_right(15) ^ MAGIC_HIGH_A)
}

fn mix_3(value: u32) -> u32 {
    (value >> 9).wrapping_add(MAGIC_HIGH_B.wrapping_mul((value ^ MAGIC_LOW_A).rotate_left(3)))
}

fn mix_4(value: u32) -> u32 {
    value.rotate_right(28) ^ MAGIC_LOW_A.wrapping_mul((value ^ MAGIC_HI).rotate_right(9))
}

fn mix_5(value: u32) -> u32 {
    value
        .rotate_right(12)
        .wrapping_add(MAGIC_LOW_B.wrapping_mul(value.wrapping_sub(MAGIC_HI).rotate_right(14)))
}

fn mix_6(value: u32) -> u32 {
    value.rotate_right(11) ^ MAGIC_HIGH_A.wrapping_mul((value ^ MAGIC_HIGH_B).rotate_left(2))
}

fn mix_7(value: u32) -> u32 {
    value.wrapping_sub(MAGIC_LO).wrapping_sub(MAGIC_HIGH_B)
}

fn mix_8(value: u32) -> u32 {
    MAGIC_LOW_A
        .wrapping_mul((value ^ MAGIC_HIGH_A).rotate_left(2))
        .wrapping_sub(value.rotate_right(18))
}

fn seed_mix(value: u32) -> u32 {
    MAGIC_LOW_B
        .wrapping_mul(value.wrapping_sub(MAGIC_HI).rotate_right(18))
        .wrapping_sub(value.rotate_right(9))
}

fn finish_mix(value: u32) -> u32 {
    MAGIC_LOW_A
        .wrapping_mul(value.wrapping_add(MAGIC_HI).rotate_right(10))
        .wrapping_sub(value.rotate_right(29))
}

const FORWARD_ROUNDS: [fn(u32) -> u32; 8] =
    [mix_1, mix_2, mix_3, mix_4, mix_5, mix_6, mix_7, mix_8];
const REVERSE_ROUNDS: [fn(u32) -> u32; 8] =
    [mix_8, mix_7, mix_6, mix_5, mix_4, mix_3, mix_2, mix_1];

fn forward_rounds(first: u32, second: u32) -> (u32, u32) {
    let mut low = first;
    let mut high = second;
    for round in FORWARD_ROUNDS {
        let next = low ^ round(high);
        low = high;
        high = next;
    }
    (low, high)
}

fn reverse_rounds(first: u32, second: u32) -> (u32, u32) {
    let mut low = first;
    let mut high = second;
    for round in REVERSE_ROUNDS {
        let next = high ^ round(low);
        high = low;
        low = next;
    }
    (low, high)
}

fn initial_cipher_state() -> u32 {
    let seed = !(MAGIC_LOW_A.wrapping_mul(MAGIC_HI.rotate_right(10)));
    forward_rounds(0, seed).1
}

struct ChallengeCipher {
    low: u32,
    high: u32,
    previous_plain: u64,
}

impl ChallengeCipher {
    fn new(iv: u32) -> Self {
        Self {
            low: initial_cipher_state() ^ iv,
            high: 0,
            previous_plain: u64::from(iv),
        }
    }

    fn transform_block(&mut self, block: u64) -> u64 {
        let block_low = block as u32;
        let block_high = (block >> 32) as u32;
        let seed_low = self.low ^ block_low;
        let seed_high = self.high ^ block_high ^ seed_mix(seed_low);
        let (mixed_low, mixed_high) = reverse_rounds(seed_low, seed_high);
        let plain_low = self.previous_plain as u32;
        let plain_high = (self.previous_plain >> 32) as u32;
        let next_low = plain_low ^ mixed_low ^ finish_mix(mixed_high);
        let next_high = mixed_high ^ plain_high;
        self.low = next_low;
        self.high = next_high;
        self.previous_plain = block;
        (u64::from(next_low)) | (u64::from(next_high) << 32)
    }
}

fn obfuscate_challenge(buffer: &mut [u8; 2048]) {
    let iv = u32::from_le_bytes(buffer[4..8].try_into().expect("iv slice"));
    let mut cipher = ChallengeCipher::new(iv);
    buffer[4..8].copy_from_slice(&cipher.low.to_le_bytes());
    for chunk in buffer.chunks_exact_mut(8).skip(1) {
        let block = u64::from_le_bytes(chunk.try_into().expect("block slice"));
        chunk.copy_from_slice(&cipher.transform_block(block).to_le_bytes());
    }
}

/// Builds the pair of CLEP v2/v4 challenge blobs sent as components 8196/8197.
pub fn build_challenges(smbios: [u8; 256], disk_serial: [u8; 64]) -> ([u8; 2048], [u8; 2048]) {
    let mut v2 = [0u8; 2048];
    v2[0..4].copy_from_slice(&2u32.to_le_bytes());
    v2[4..260].copy_from_slice(&smbios);
    v2[260..324].copy_from_slice(&disk_serial);
    v2[324..328].fill(0);
    v2[328] = 1;

    let mut v4 = [0u8; 2048];
    v4[0..4].copy_from_slice(&4u32.to_le_bytes());
    v4[4..260].copy_from_slice(&smbios);
    v4[260..324].copy_from_slice(&disk_serial);
    v4[1231..1235].copy_from_slice(&1u32.to_le_bytes());

    obfuscate_challenge(&mut v2);
    obfuscate_challenge(&mut v4);
    (v2, v4)
}

pub struct SigningState {
    version: u32,
    payload: [u8; 544],
    schedule: [u32; 58],
}

pub struct HmacState {
    version: u32,
    payload: [u8; 48],
    schedule: [u32; 58],
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..offset + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_le_bytes)
}

fn parse_schedule(bytes: &[u8], offset: usize) -> Option<[u32; 58]> {
    let mut schedule = [0u32; 58];
    for (index, slot) in schedule.iter_mut().enumerate() {
        *slot = read_u32(bytes, offset + index * 4)?;
    }
    Some(schedule)
}

fn decrypt_key_schedule(schedule: &[u32; 58]) -> [u8; 16] {
    let words = [
        schedule[46] ^ schedule[56] ^ 0xE20D_F371 ^ 0xCCB2_2FE6,
        schedule[36] ^ schedule[47] ^ 0xDF08_0E39,
        schedule[40] ^ schedule[51] ^ 0x6D09_B2F5 ^ 0x2AE1_7AB9,
        schedule[30] ^ schedule[41] ^ 0x3728_8CEC,
    ];
    let mut key = [0u8; 16];
    for (index, word) in words.iter().enumerate() {
        key[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    key
}

fn decrypt_cbc_zero_iv<const N: usize>(schedule: &[u32; 58], data: &[u8; N]) -> [u8; N] {
    assert!(N % 16 == 0);
    let key = decrypt_key_schedule(schedule);
    let cipher = aes09::Aes128::new(&key.into());
    let mut output = [0u8; N];
    let mut previous = [0u8; 16];
    for offset in (0..N).step_by(16) {
        let ciphertext: [u8; 16] = data[offset..offset + 16].try_into().expect("aes block");
        let mut block = ciphertext;
        cipher.decrypt_block((&mut block).into());
        for index in 0..16 {
            output[offset + index] = block[index] ^ previous[index];
        }
        previous = ciphertext;
    }
    output
}

impl SigningState {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let version = read_u32(bytes, 0)?;
        if version != 4 {
            return None;
        }
        let mut payload = [0u8; 544];
        payload.copy_from_slice(bytes.get(4..548)?);
        let schedule = parse_schedule(bytes, 548)?;
        Some(Self {
            version,
            payload,
            schedule,
        })
    }

    pub fn rsa_key_blob(&self) -> [u8; 544] {
        debug_assert_eq!(self.version, 4);
        decrypt_cbc_zero_iv(&self.schedule, &self.payload)
    }
}

impl HmacState {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let version = read_u32(bytes, 0)?;
        if version != 4 {
            return None;
        }
        let mut payload = [0u8; 48];
        payload.copy_from_slice(bytes.get(4..52)?);
        let schedule = parse_schedule(bytes, 52)?;
        Some(Self {
            version,
            payload,
            schedule,
        })
    }

    pub fn secret(&self) -> [u8; 32] {
        debug_assert_eq!(self.version, 4);
        let clear = decrypt_cbc_zero_iv(&self.schedule, &self.payload);
        clear[12..44].try_into().expect("hmac secret")
    }
}

/// Locates the CLEP signing state block in a base64-encoded SPLicenseBlock.
pub fn signing_state_from_splicense(encoded: &str) -> Result<SigningState, String> {
    let bytes = BASE64_STANDARD
        .decode(encoded)
        .map_err(|error| format!("设备许可证不是有效的 Base64：{error}"))?;
    if bytes.len() < 8 {
        return Err("设备许可证数据过短".to_string());
    }
    let mut offset = 8usize;
    while offset + 8 <= bytes.len() {
        let block_id = read_u32(&bytes, offset).ok_or_else(|| "设备许可证块头损坏".to_string())?;
        let size = read_u32(&bytes, offset + 4).ok_or_else(|| "设备许可证块大小损坏".to_string())?
            as usize;
        offset += 8;
        let end = offset
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "设备许可证块越界".to_string())?;
        if block_id == SIGN_STATE_BLOCK {
            return SigningState::parse(&bytes[offset..end])
                .ok_or_else(|| "设备许可证中的 CLEP 签名状态格式不受支持".to_string());
        }
        offset = end;
    }
    Err("设备许可证未包含 CLEP 签名状态".to_string())
}

fn big_uint(bytes: &[u8]) -> Result<BoxedUint, rsa::Error> {
    Ok(BoxedUint::from_be_slice_vartime(bytes))
}

/// Decodes a BCRYPT_RSAPRIVATE_BLOB (RSA2) into an rsa::PrivateKey.
pub fn rsa_private_from_blob(blob: &[u8]) -> Result<PrivateKey, rsa::Error> {
    if blob.len() < 24 {
        return Err(rsa::Error::InvalidArguments);
    }
    let magic = u32::from_le_bytes(blob[0..4].try_into().unwrap());
    if magic != u32::from_le_bytes(*b"RSA2") {
        return Err(rsa::Error::InvalidArguments);
    }
    let exp_len = u32::from_le_bytes(blob[8..12].try_into().unwrap()) as usize;
    let mod_len = u32::from_le_bytes(blob[12..16].try_into().unwrap()) as usize;
    let p_len = u32::from_le_bytes(blob[16..20].try_into().unwrap()) as usize;
    let q_len = u32::from_le_bytes(blob[20..24].try_into().unwrap()) as usize;
    let mut cursor = 24usize;
    let take = |cursor: &mut usize, len: usize| -> Result<&[u8], rsa::Error> {
        let end = cursor
            .checked_add(len)
            .ok_or(rsa::Error::InvalidArguments)?;
        let slice = blob.get(*cursor..end).ok_or(rsa::Error::InvalidArguments)?;
        *cursor = end;
        Ok(slice)
    };
    let exponent = big_uint(take(&mut cursor, exp_len)?)?;
    let _modulus = take(&mut cursor, mod_len)?;
    let prime_p = big_uint(take(&mut cursor, p_len)?)?;
    let prime_q = big_uint(take(&mut cursor, q_len)?)?;
    PrivateKey::from_p_q(prime_p, prime_q, exponent)
}
