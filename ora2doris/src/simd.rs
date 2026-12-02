//! 16-byte SIMD scans used on the CSV formatting hot path.
//!
//! One pass over a text value answers "is it pure ASCII and free of the bytes that need
//! special handling (column separator, line delimiter, and in quote mode `"` and `\`)?".
//! Before, the same value was walked twice (is_ascii, then memchr2/memchr3 + memchr).
//!
//! x86_64 uses SSE2 and aarch64 uses NEON. Both are part of the base instruction set of their
//! targets, so no runtime CPU detection and no `-C target-cpu` is needed. Other targets get a
//! scalar version with the same results.
//!
//! The scans read 16 bytes at a time and may read past the end of the value, up to 15 bytes
//! into the slack that every column buffer carries ([`PAD`]); those lanes are masked out.

/// Readable slack after every fetch buffer, so a 16-byte load may start at any value.
pub const PAD: usize = 16;

/// Needle bytes looked for, besides bytes >= 0x80. Unused slots repeat a used byte.
pub type Needles = [u8; 4];

/// `buf` starts at the value and holds at least `len + PAD` bytes (value + slack).
/// Returns true when buf[..len] is all ASCII and contains none of `k`.
#[inline]
pub fn clean(buf: &[u8], len: usize, k: Needles) -> bool {
    if buf.len() < len + PAD {
        return clean_scalar(&buf[..len], k);
    }
    if len < 16 {
        // one masked load covers the whole value
        return !hit16(&buf[..16], k, len);
    }
    let mut i = 0;
    while i + 16 <= len {
        if hit16(&buf[i..i + 16], k, 16) {
            return false;
        }
        i += 16;
    }
    // the last partial chunk: re-read the final 16 bytes (overlapping is harmless)
    i == len || !hit16(&buf[len - 16..len], k, 16)
}

/// Index of the first byte >= 0x80 in `s`, or s.len().
#[inline]
pub fn ascii_prefix(s: &[u8]) -> usize {
    let mut i = 0;
    let k = [0x80; 4]; // never equal to an ASCII byte; only the high bit matters
    while i + 16 <= s.len() {
        if hit16(&s[i..i + 16], k, 16) {
            break;
        }
        i += 16;
    }
    i + s[i..].iter().position(|&b| b >= 0x80).unwrap_or(s.len() - i)
}

fn clean_scalar(s: &[u8], k: Needles) -> bool {
    s.iter().all(|&b| b < 0x80 && b != k[0] && b != k[1] && b != k[2] && b != k[3])
}

/// Any of the first `n` bytes of c[..16] >= 0x80 or equal to a needle?
#[inline(always)]
fn hit16(c: &[u8], k: Needles, n: usize) -> bool {
    debug_assert!(c.len() >= 16 && n <= 16);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: c holds at least 16 bytes (checked by every caller); SSE2 is baseline on x86_64.
    unsafe {
        use std::arch::x86_64::*;
        let v = _mm_loadu_si128(c.as_ptr() as *const __m128i);
        let mut m = _mm_movemask_epi8(v); // high bit set = non-ASCII
        for &x in &k {
            m |= _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_set1_epi8(x as i8)));
        }
        let lanes = if n >= 16 { 0xFFFF } else { (1i32 << n) - 1 };
        (m & lanes) != 0
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: c holds at least 16 bytes (checked by every caller); NEON is baseline on aarch64.
    unsafe {
        use std::arch::aarch64::*;
        const IDX: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let v = vld1q_u8(c.as_ptr());
        let mut h = vcgeq_u8(v, vdupq_n_u8(0x80));
        for &x in &k {
            h = vorrq_u8(h, vceqq_u8(v, vdupq_n_u8(x)));
        }
        let lanes = vcltq_u8(vld1q_u8(IDX.as_ptr()), vdupq_n_u8(n as u8));
        vmaxvq_u8(vandq_u8(h, lanes)) != 0
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        !clean_scalar(&c[..n], k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_scalar() {
        let k = [1, b'\n', 1, 1];
        let mut seed = 7u32;
        for len in 0..80 {
            for _ in 0..200 {
                let mut buf = vec![0u8; len + PAD];
                for b in buf.iter_mut() {
                    seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                    // mostly plain ASCII, sometimes a needle or a high byte, also in the slack
                    *b = match seed >> 24 {
                        0..=3 => 1,
                        4..=7 => b'\n',
                        8..=11 => 0xE4,
                        x => b' ' + (x % 90) as u8,
                    };
                }
                assert_eq!(clean(&buf, len, k), clean_scalar(&buf[..len], k), "len {len} {buf:?}");
                assert_eq!(clean(&buf[..len], len, k), clean_scalar(&buf[..len], k)); // no slack
                let want = buf[..len].iter().position(|&b| b >= 0x80).unwrap_or(len);
                assert_eq!(ascii_prefix(&buf[..len]), want);
            }
        }
    }
}
