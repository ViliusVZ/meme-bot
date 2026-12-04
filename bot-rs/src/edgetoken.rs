//! Port of `edgetoken.ts`: the Edge read-aloud endpoint's request token (`Sec-MS-GEC`), as the
//! `edge-tts` Python package (7.3.1, drm.py) computes it: a keyed SHA-256 and a CS64 checksum of
//! the 5-minute Windows file time and the public client token, "<16 hex>-<64 hex>". Pure
//! arithmetic, ported line for line (every sum mod 2^32); `tests/tts.rs` checks it against the
//! values the Python package printed. When Microsoft changes this, Tts fails with TtsUnavailable
//! and the clip cache keeps what was already said.

pub const TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
pub const CHROMIUM_FULL_VERSION: &str = "143.0.3650.75";
pub const SEC_MS_GEC_VERSION: &str = "2-143.0.3650.75";
const WIN_EPOCH: i128 = 11_644_473_600;

const SHA256_INITIAL: [u32; 8] = [0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19];
const SHA256_STATE: [u32; 8] = [0xfd9f_bea2, 0x9124_3ce7, 0xbe49_9094, 0xcd2e_1e0a, 0x6c00_6f49, 0x04bd_35ab, 0xfeb0_a7e4, 0x03ef_fbd2];
const SHA256_SCHEDULE: [u32; 14] = [
    0xeb24_bf9e, 0x1558_691f, 0xa0c0_9ee2, 0x0cfa_32ba, 0xa622_ee8c, 0xd1dd_9491, 0xc0dd_25a0, 0xf9e7_0ab6, 0xf0c3_1573, 0x7058_ce4e, 0x7188_e606, 0x00e5_ab33,
    0xd258_b060, 0x7276_6564,
];
const K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3,
    0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
    0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13,
    0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
    0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3, 0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208,
    0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
];
const ADJUSTMENT: u32 = 0xc9dc_06a7;
const SIGMA0_ADJUSTMENT: u32 = 0x059c_0b80;
const SIGMA1_ADJUSTMENT: u32 = 0x000b_92c0;
const CS64: [(u32, u32); 14] = [
    (0xe82e_91b1, 0xb327_00d0),
    (0x44de_24c6, 0x88df_f51d),
    (0x3beb_65bc, 0x2951_4038),
    (0xc89c_5933, 0xb328_cbdf),
    (0x8d1e_c211, 0xd405_b4d5),
    (0x314e_f5d5, 0x26e5_5f3c),
    (0xe924_91b1, 0x6078_01c6),
    (0xf0a5_b9d5, 0x82b2_c1fb),
    (0x0606_4cf3, 0xfa51_a3da),
    (0xda79_fa60, 0x207c_c464),
    (0xbed2_0560, 0x3c3c_74f3),
    (0x89f9_c9f8, 0xd2d1_4b61),
    (0x35fa_38c6, 0xbb04_a2c1),
    (0xcb49_e3c6, 0xc562_6167),
];
const CS64_FACTOR: u32 = 0x8289_3933;
const CS64_ADJUSTMENT0: u32 = 0xf2f9_0b1a;
const CS64_ADJUSTMENT1: u32 = 0x0b1a_0000;

fn block_k() -> [u32; 64] {
    let mut k = K;
    k[14] = ADJUSTMENT;
    k
}

fn add(xs: &[u32]) -> u32 {
    xs.iter().fold(0u32, |a, b| a.wrapping_add(*b))
}
const fn mul(a: u32, b: u32) -> u32 {
    a.wrapping_mul(b)
}
const fn rol16(x: u32) -> u32 {
    x.rotate_left(16)
}
const fn sigma0(x: u32) -> u32 {
    x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)
}
const fn sigma1(x: u32) -> u32 {
    x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10)
}
fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn rounds(state: &[u32; 8], words: &[u32], first: usize) -> [u32; 8] {
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    let k = if first == 14 { block_k() } else { K };
    for i in first..64 {
        let t1 = add(&[h, e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25), g ^ (e & (f ^ g)), k[i], words[i]]);
        let t2 = add(&[a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22), (a & b) | (c & (a | b))]);
        (a, b, c, d, e, f, g, h) = (add(&[t1, t2]), a, b, c, add(&[d, t1]), e, f, g);
    }
    [a, b, c, d, e, f, g, h]
}

fn expand(words: &mut Vec<u32>, first: usize) {
    for i in first..64 {
        let w = add(&[sigma1(words[i - 2]), words[i - 7], sigma0(words[i - 15]), words[i - 16]]);
        words.push(w);
    }
}

fn init(data: &[u8]) -> [u32; 8] {
    let mut words: Vec<u32> = vec![0; 14];
    words.push((u32::from(data[0]) << 16) | (u32::from(data[1]) << 8) | u32::from(data[2]));
    words.push(be32(data, 3));
    for i in 16..30 {
        let mut value = SHA256_SCHEDULE[i - 16];
        if i - 2 >= 14 {
            value = add(&[value, if i == 16 { sigma1(words[i - 2]) ^ SIGMA1_ADJUSTMENT } else { sigma1(words[i - 2]) }]);
        }
        if i - 7 >= 14 {
            value = add(&[value, words[i - 7]]);
        }
        if i - 15 >= 14 {
            value = add(&[value, if i == 29 { sigma0(words[i - 15]) ^ SIGMA0_ADJUSTMENT } else { sigma0(words[i - 15]) }]);
        }
        words.push(value);
    }
    words.push(add(&[sigma1(words[28]), words[23], sigma0(words[15]), words[14], ADJUSTMENT]).wrapping_sub(K[14]));
    expand(&mut words, 31);
    let working = rounds(&SHA256_STATE, &words, 14);
    std::array::from_fn(|i| SHA256_INITIAL[i].wrapping_add(working[i]))
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let length = 57 + data.len() as i64;
    let pad_len = ((55 - length) % 64 + 64) % 64;
    let mut padded = vec![0u8; data.len() - 7 + 1 + pad_len as usize + 8];
    padded[..data.len() - 7].copy_from_slice(&data[7..]);
    padded[data.len() - 7] = 0x80;
    let n = padded.len();
    padded[n - 8..].copy_from_slice(&((length * 8) as u64).to_be_bytes());
    let mut state = init(&data[..7]);
    for off in (0..padded.len()).step_by(64) {
        let mut words: Vec<u32> = (0..16).map(|i| be32(&padded, off + i * 4)).collect();
        expand(&mut words, 16);
        let working = rounds(&state, &words, 0);
        state = std::array::from_fn(|i| state[i].wrapping_add(working[i]));
    }
    let mut out = [0u8; 32];
    for (i, x) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

fn words_le(data: &[u8]) -> Vec<u32> {
    let mut padded = data.to_vec();
    padded.resize(data.len().div_ceil(4) * 4, 0);
    let mut words: Vec<u32> = padded.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    if words.len() % 2 == 1 {
        words.push(0);
    }
    words
}

fn cs64(data: &[u8], digest: &[u8; 32]) -> (u32, u32) {
    let key_a = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) | 1;
    let key_b = u32::from_le_bytes([digest[4], digest[5], digest[6], digest[7]]) | 1;
    let factors = [mul(key_a, CS64_FACTOR), mul(key_b, CS64_FACTOR)];
    let mut terms: Vec<u32> = CS64.iter().enumerate().map(|(i, (c, _))| mul(*c, factors[i % 2])).collect();
    let mut offsets: Vec<u32> = CS64.iter().map(|(_, o)| *o).collect();
    let mut prefixed = vec![0u8; data.len() + 1];
    prefixed[1..].copy_from_slice(data);
    for (i, word) in words_le(&prefixed).into_iter().enumerate() {
        let mut term = mul(word, if i % 2 == 0 { key_a } else { key_b });
        let mut offset = mul(rol16(word), if i % 2 == 0 { 0xef05_69fb } else { 0xc317_13db });
        if i == 0 {
            term = add(&[term, mul(CS64_ADJUSTMENT0, factors[0])]);
            offset = add(&[offset, CS64_ADJUSTMENT1]);
        }
        terms.push(term);
        offsets.push(offset);
    }
    let (mut swap_acc, mut swap_last, mut state, mut acc) = (0u32, 0u32, 0u32, 0u32);
    for i in (0..terms.len()).step_by(2) {
        let (x, y) = (terms[i], terms[i + 1]);
        let mut t = rol16(add(&[offsets[i], x]));
        let mut q = mul(t, 0x76f5_0f34);
        swap_acc = add(&[swap_acc, add(&[mul(rol16(q), 0xc3ef_ea97), q])]);
        t = rol16(add(&[offsets[i + 1], y]));
        q = mul(t, 0x1881_ce3c);
        swap_last = add(&[mul(rol16(q), 0x35bd_1ec9), q]);
        swap_acc = add(&[swap_acc, swap_last]);
        state = add(&[mul(state, key_a), x]);
        state = mul(rol16(state), 0xcf98_b111);
        state = mul(rol16(state), 0x8708_5b9f);
        state = mul(rol16(state), 0x12ce_b96d);
        state = mul(rol16(state), 0x257e_1d83);
        acc = add(&[acc, state]);
        t = add(&[mul(state, key_b), y]);
        t = mul(rol16(t), 0xa274_16f5);
        t = mul(rol16(t), 0xd383_96ff);
        state = mul(rol16(mul(rol16(t), 0x7c93_2b89)), 0xbfa4_9f69);
        acc = add(&[acc, state]);
    }
    (swap_last ^ state, swap_acc ^ acc)
}

/// The token for a moment (unix seconds): the same for the whole 5-minute window it falls in.
#[must_use]
pub fn sec_ms_gec(unix_seconds: f64) -> String {
    let mut ticks = unix_seconds.floor() as i128 + WIN_EPOCH;
    ticks -= ticks % 300;
    ticks *= 10_000_000;
    let data = format!("{ticks}{TRUSTED_CLIENT_TOKEN}").into_bytes();
    let digest = sha256(&data);
    let (a, b) = cs64(&data, &digest);
    let mut words = [0u8; 8];
    words[..4].copy_from_slice(&a.to_le_bytes());
    words[4..].copy_from_slice(&b.to_le_bytes());
    format!("{}-{}", hex::encode_upper(words), hex::encode_upper(digest))
}
