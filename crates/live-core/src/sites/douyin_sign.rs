//! Douyin request signatures, written from scratch in Rust.
//!
//! `a_bogus` is the query-string signature Douyin's web API checks. The
//! algorithm (SM3 hashes, RC4 and a custom base64 alphabet) is public; this
//! follows the reconstruction the original Simple Live shipped as JavaScript,
//! and matches its output byte for byte (see the tests).
//!
//! Values are kept as `u32` "char codes" rather than bytes on purpose: the
//! original builds JavaScript strings from numbers that can exceed 255 (the
//! high part of the timestamp), and the server expects exactly that output.

/// SM3 (GB/T 32905-2016).
pub(crate) fn sm3(data: &[u8]) -> [u8; 32] {
    let mut v: [u32; 8] = [
        0x7380166f, 0x4914b2b9, 0x172442d7, 0xda8a0600, 0xa96f30bc, 0x163138aa, 0xe38dee4d, 0xb0fb0e4e,
    ];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 68];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[4 * i..4 * i + 4].try_into().unwrap());
        }
        for j in 16..68 {
            let x = w[j - 16] ^ w[j - 9] ^ w[j - 3].rotate_left(15);
            w[j] = (x ^ x.rotate_left(15) ^ x.rotate_left(23)) ^ w[j - 13].rotate_left(7) ^ w[j - 6];
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = v;
        for j in 0..64 {
            let t: u32 = if j < 16 { 0x79cc4519 } else { 0x7a879d8a };
            let ss1 = a.rotate_left(12).wrapping_add(e).wrapping_add(t.rotate_left(j as u32 % 32)).rotate_left(7);
            let ss2 = ss1 ^ a.rotate_left(12);
            let (ff, gg) = if j < 16 { (a ^ b ^ c, e ^ f ^ g) } else { ((a & b) | (a & c) | (b & c), (e & f) | (!e & g)) };
            let tt1 = ff.wrapping_add(d).wrapping_add(ss2).wrapping_add(w[j] ^ w[j + 4]);
            let tt2 = gg.wrapping_add(h).wrapping_add(ss1).wrapping_add(w[j]);
            d = c;
            c = b.rotate_left(9);
            b = a;
            a = tt1;
            h = g;
            g = f.rotate_left(19);
            f = e;
            e = tt2 ^ tt2.rotate_left(9) ^ tt2.rotate_left(17);
        }
        for (r, n) in v.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *r ^= n;
        }
    }
    let mut out = [0u8; 32];
    for (i, r) in v.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&r.to_be_bytes());
    }
    out
}

/// RC4 over char codes (codes above 255 are kept, as JavaScript would).
fn rc4(plain: &[u32], key: &[u32]) -> Vec<u32> {
    let mut s: Vec<u32> = (0..256).collect();
    let mut j = 0usize;
    for i in 0..256 {
        j = (j + s[i] as usize + key[i % key.len()] as usize) % 256;
        s.swap(i, j);
    }
    let (mut i, mut j) = (0usize, 0usize);
    plain
        .iter()
        .map(|&p| {
            i = (i + 1) % 256;
            j = (j + s[i] as usize) % 256;
            s.swap(i, j);
            s[(s[i] + s[j]) as usize % 256] ^ p
        })
        .collect()
}

/// Base64-style encoding with Douyin's alphabets, three codes to four chars.
fn encode(codes: &[u32], alphabet: &[u8]) -> String {
    let at = |i: usize| codes.get(i).copied().unwrap_or(0);
    let n = (codes.len() * 4).div_ceil(3);
    let mut out = String::with_capacity(n);
    for i in 0..n {
        let r = i / 4 * 3;
        let x = (at(r) << 16) | (at(r + 1) << 8) | at(r + 2);
        let idx = match i % 4 {
            0 => (x & 0xfc0000) >> 18,
            1 => (x & 0x3f000) >> 12,
            2 => (x & 0xfc0) >> 6,
            _ => x & 63,
        };
        out.push(alphabet[idx as usize] as char);
    }
    out
}

const S3: &[u8] = b"ckdp1h4ZKsUB80/Mfvw36XIgR25+WQAlEi7NLboqYTOPuzmFjJnryx9HVGDaStCe";
const S4: &[u8] = b"Dkdpgh2ZmsQB80/MfvV36XI1R45-WUAlEixNLwoqYTOPuzKFjJnry79HbGcaStCe";
const WINDOW_ENV: &str = "1536|747|1536|834|0|30|0|0|1536|834|1536|864|1525|747|24|24|Win32";

fn sm3_twice(s: &[u8]) -> [u8; 32] {
    sm3(&sm3(s))
}

/// `a_bogus` for a query string. `now_ms` is the current time; `random` are
/// three numbers in 0..10000.
pub(crate) fn a_bogus_with(query: &str, user_agent: &str, now_ms: u64, random: [u32; 3]) -> String {
    let params = sm3_twice(format!("{query}cus").as_bytes());
    let cus = sm3_twice(b"cus");
    let ua_codes: Vec<u32> = user_agent.bytes().map(u32::from).collect();
    let ua = sm3(encode(&rc4(&ua_codes, &[0, 1, 14]), S3).as_bytes());

    let t = now_ms;
    let tb = |shift: u32| ((t as u32) >> shift) & 255;
    let (t_hi, t_hi2) = ((t >> 32) as u32, (t >> 40) as u32);
    let (page_id, aid) = (6241u32, 6383u32);
    let env: Vec<u32> = WINDOW_ENV.bytes().map(u32::from).collect();
    let env_len = env.len() as u32;

    // Field values, named by their index in the original's table.
    let b18 = 44;
    let (b20, b21, b22, b23) = (tb(24), tb(16), tb(8), tb(0));
    let (b26, b27, b28, b29) = (0, 0, 0, 0);
    let (b30, b31, b32, b33) = (0, 1, 0, 0);
    let (b34, b35, b36, b37) = (0, 0, 0, 14);
    let (b38, b39) = (params[21] as u32, params[22] as u32);
    let (b40, b41) = (cus[21] as u32, cus[22] as u32);
    let (b42, b43) = (ua[23] as u32, ua[24] as u32);
    let (b44, b45, b46, b47) = (b20, b21, b22, b23);
    let b48 = 3;
    let (b49, b50) = (t_hi, t_hi2);
    let (b24, b25) = (t_hi, t_hi2);
    let (b52, b53, b54, b55) = ((page_id >> 24) & 255, (page_id >> 16) & 255, (page_id >> 8) & 255, page_id & 255);
    let (b57, b58, b59, b60) = (aid & 255, (aid >> 8) & 255, (aid >> 16) & 255, (aid >> 24) & 255);
    let (b65, b66) = (env_len & 255, (env_len >> 8) & 255);
    let (b70, b71) = (0, 0);
    let b72 = [
        b18, b20, b26, b30, b38, b40, b42, b21, b27, b31, b35, b39, b41, b43, b22, b28, b32, b36, b23, b29, b33, b37,
        b44, b45, b46, b47, b48, b49, b50, b24, b25, b52, b53, b54, b55, b57, b58, b59, b60, b65, b66, b70, b71,
    ]
    .iter()
    .fold(0, |x, y| x ^ y);
    let mut bb = vec![
        b18, b20, b52, b26, b30, b34, b58, b38, b40, b53, b42, b21, b27, b54, b55, b31, b35, b57, b39, b41, b43, b22,
        b28, b32, b60, b36, b23, b29, b33, b37, b44, b45, b59, b46, b47, b48, b49, b50, b24, b25, b65, b66, b70, b71,
    ];
    bb.extend(env);
    bb.push(b72);

    let mut out = Vec::with_capacity(12 + bb.len());
    for (r, opt) in random.iter().zip([[3u32, 45], [1, 0], [1, 5]]) {
        out.extend([
            (r & 170) | (opt[0] & 85),
            (r & 85) | (opt[0] & 170),
            ((r >> 8) & 170) | (opt[1] & 85),
            ((r >> 8) & 85) | (opt[1] & 170),
        ]);
    }
    out.extend(rc4(&bb, &[121]));
    encode(&out, S4) + "="
}

pub(crate) fn a_bogus(query: &str, user_agent: &str) -> String {
    use rand::Rng;
    let mut rng = rand::rng();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    a_bogus_with(query, user_agent, now, [rng.random_range(0..10000), rng.random_range(0..10000), rng.random_range(0..10000)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sm3_known_answer() {
        let h = sm3(b"abc");
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "66c7f0f462eeedd9d1f2d46bdc10e4e24167c4875cf2f7a2297da02b8f4ba8e0");
    }

    /// Reference output of the original script with time and Math.random fixed.
    #[test]
    fn a_bogus_matches_reference() {
        let ua = super::super::douyin::UA;
        let s = a_bogus_with("aid=6383&live_id=1&msToken=abc", ua, 1765600000123, [1234, 5678, 9012]);
        assert_eq!(
            s,
            "E7mhBdugDifihdWk542LfY3q6Uq3Y2220trEMD2fXVvwpL39HMTa9exoEOGvJFEjiG/BIeYjy4hbT3ohrQ2y8qwf9W0L/25gsDSkKl12so0j53inCLf/E0iE5hsAtFH8svr4iKi8owICSYyhldAJ5kIlO62-zo0/9A8="
        );
    }
}
