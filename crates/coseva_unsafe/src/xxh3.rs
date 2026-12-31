// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime-dispatched AVX2 XXH3-128 implementation for `x86_64` inputs larger than 240 bytes.
//!
//! The accelerated backend is compiled only for `x86_64` and requires runtime
//! AVX2 support. Shorter inputs (`<= 240` bytes), hosts without AVX2, and all
//! other targets (including 32-bit x86) fall back to the caller's scalar/SSE2
//! `xxhash-rust` implementation.

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m256i, _mm256_add_epi64, _mm256_loadu_si256, _mm256_mul_epu32, _mm256_set1_epi32, _mm256_shuffle_epi32, _mm256_slli_epi64,
    _mm256_srli_epi64, _mm256_storeu_si256, _mm256_xor_si256,
};
#[cfg(target_arch = "x86_64")]
use core::fmt;

#[cfg(target_arch = "x86_64")]
const PRIME32_1: u32 = 0x9E37_79B1;
#[cfg(target_arch = "x86_64")]
const PRIME32_2: u32 = 0x85EB_CA77;
#[cfg(target_arch = "x86_64")]
const PRIME32_3: u32 = 0xC2B2_AE3D;
#[cfg(target_arch = "x86_64")]
const PRIME64_1: u64 = 0x9E37_79B1_85EB_CA87;
#[cfg(target_arch = "x86_64")]
const PRIME64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
#[cfg(target_arch = "x86_64")]
const PRIME64_3: u64 = 0x1656_67B1_9E37_79F9;
#[cfg(target_arch = "x86_64")]
const PRIME64_4: u64 = 0x85EB_CA77_C2B2_AE63;
#[cfg(target_arch = "x86_64")]
const PRIME64_5: u64 = 0x27D4_EB2F_1656_67C5;
#[cfg(target_arch = "x86_64")]
const PRIME_MX1: u64 = 0x1656_6791_9E37_79F9;

#[cfg(target_arch = "x86_64")]
const STRIPE_LEN: usize = 64;
#[cfg(target_arch = "x86_64")]
const SECRET_CONSUME_RATE: usize = 8;
#[cfg(target_arch = "x86_64")]
const SECRET_DEFAULT_SIZE: usize = 192;
#[cfg(target_arch = "x86_64")]
const STRIPES_PER_BLOCK: usize = (SECRET_DEFAULT_SIZE - STRIPE_LEN) / SECRET_CONSUME_RATE;
#[cfg(target_arch = "x86_64")]
const BLOCK_LEN: usize = STRIPE_LEN * STRIPES_PER_BLOCK;
#[cfg(target_arch = "x86_64")]
const SECRET_LASTACC_START: usize = 7;
#[cfg(target_arch = "x86_64")]
const SECRET_MERGEACCS_START: usize = 11;
#[cfg(target_arch = "x86_64")]
const MIDSIZE_MAX: usize = 240;
#[cfg(any(test, target_arch = "x86_64"))]
const INTERNAL_BUF_LEN: usize = 256;

#[cfg(target_arch = "x86_64")]
const INIT_ACC: [u64; 8] = [
    PRIME32_3 as u64,
    PRIME64_1,
    PRIME64_2,
    PRIME64_3,
    PRIME64_4,
    PRIME32_2 as u64,
    PRIME64_5,
    PRIME32_1 as u64,
];

/// Standard 192-byte XXH3 default secret defined by the XXH3 specification.
#[cfg(target_arch = "x86_64")]
#[repr(align(32))]
struct AlignedSecret([u8; SECRET_DEFAULT_SIZE]);

#[cfg(target_arch = "x86_64")]
static DEFAULT_SECRET: AlignedSecret = AlignedSecret([
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad, 0x1c, 0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90,
    0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67, 0x1f, 0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d,
    0xcc, 0xff, 0x72, 0x21, 0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26, 0x4c, 0x3c, 0x28,
    0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e, 0xa3, 0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e,
    0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8, 0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b,
    0x4f, 0x1d, 0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64, 0xea, 0xc5, 0xac, 0x83,
    0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb, 0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16,
    0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e, 0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce,
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
]);

#[cfg(target_arch = "x86_64")]
fn avalanche(mut x: u64) -> u64 {
    x ^= x >> 37;
    x = x.wrapping_mul(PRIME_MX1);
    x ^ (x >> 32)
}

#[cfg(target_arch = "x86_64")]
fn read_le_u64(bytes: &[u8], offset: usize) -> u64 {
    let chunk: [u8; 8] = bytes[offset..offset + 8].try_into().unwrap_or([0; 8]);
    u64::from_le_bytes(chunk)
}

#[cfg(target_arch = "x86_64")]
#[expect(
    clippy::cast_possible_truncation,
    reason = "extracts the low 64 bits of the 128-bit product for XXH3 folding"
)]
fn mul128_fold64(lhs: u64, rhs: u64) -> u64 {
    let prod = u128::from(lhs) * u128::from(rhs);
    (prod as u64) ^ ((prod >> 64) as u64)
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn merge_accs(acc: &[u64; 8], secret_offset: usize, start: u64) -> u64 {
    let secret = &DEFAULT_SECRET.0;
    let mut result = start;
    for i in 0..4 {
        let s0 = read_le_u64(secret, secret_offset + i * 16);
        let s1 = read_le_u64(secret, secret_offset + i * 16 + 8);
        result = result.wrapping_add(mul128_fold64(acc[i * 2] ^ s0, acc[i * 2 + 1] ^ s1));
    }
    avalanche(result)
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn finalize_accs_128(acc: &[u64; 8], total_len: u64) -> u128 {
    let low = merge_accs(acc, SECRET_MERGEACCS_START, total_len.wrapping_mul(PRIME64_1));
    let high = merge_accs(
        acc,
        SECRET_DEFAULT_SIZE - 64 - SECRET_MERGEACCS_START,
        !total_len.wrapping_mul(PRIME64_2),
    );
    u128::from(low) | (u128::from(high) << 64)
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn acc_stripe_regs(acc0: __m256i, acc1: __m256i, data: *const u8, secret: *const u8) -> (__m256i, __m256i) {
    // SAFETY: caller guarantees `data` and `secret` are valid for 64 bytes and AVX2 is active.
    unsafe {
        let d0 = _mm256_loadu_si256(data.cast::<__m256i>());
        let s0 = _mm256_loadu_si256(secret.cast::<__m256i>());
        let k0 = _mm256_xor_si256(d0, s0);
        let k0_hi = _mm256_srli_epi64(k0, 32);
        let p0 = _mm256_mul_epu32(k0, k0_hi);
        let d0_swap = _mm256_shuffle_epi32(d0, 0x4E);
        let acc0 = _mm256_add_epi64(_mm256_add_epi64(acc0, d0_swap), p0);

        let d1 = _mm256_loadu_si256(data.add(32).cast::<__m256i>());
        let s1 = _mm256_loadu_si256(secret.add(32).cast::<__m256i>());
        let k1 = _mm256_xor_si256(d1, s1);
        let k1_hi = _mm256_srli_epi64(k1, 32);
        let p1 = _mm256_mul_epu32(k1, k1_hi);
        let d1_swap = _mm256_shuffle_epi32(d1, 0x4E);
        let acc1 = _mm256_add_epi64(_mm256_add_epi64(acc1, d1_swap), p1);

        (acc0, acc1)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads accept arbitrary byte pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn scramble_regs(acc0: __m256i, acc1: __m256i, secret_end: *const u8, prime32: __m256i) -> (__m256i, __m256i) {
    // SAFETY: caller guarantees `secret_end` is valid for 64 bytes and AVX2 is active.
    unsafe {
        let s0 = _mm256_loadu_si256(secret_end.cast::<__m256i>());
        let x0 = _mm256_xor_si256(_mm256_xor_si256(acc0, _mm256_srli_epi64(acc0, 47)), s0);
        let lo0 = _mm256_mul_epu32(x0, prime32);
        let hi0 = _mm256_mul_epu32(_mm256_srli_epi64(x0, 32), prime32);
        let acc0 = _mm256_add_epi64(lo0, _mm256_slli_epi64(hi0, 32));

        let s1 = _mm256_loadu_si256(secret_end.add(32).cast::<__m256i>());
        let x1 = _mm256_xor_si256(_mm256_xor_si256(acc1, _mm256_srli_epi64(acc1, 47)), s1);
        let lo1 = _mm256_mul_epu32(x1, prime32);
        let hi1 = _mm256_mul_epu32(_mm256_srli_epi64(x1, 32), prime32);
        let acc1 = _mm256_add_epi64(lo1, _mm256_slli_epi64(hi1, 32));

        (acc0, acc1)
    }
}

#[cfg(target_arch = "x86_64")]
macro_rules! acc_block_regs {
    ($acc0:ident, $acc1:ident, $block_ptr:expr, $secret:expr) => {{
        let bp = $block_ptr;
        let sec = $secret;
        macro_rules! stripe {
            ($s:expr) => {
                ($acc0, $acc1) = acc_stripe_regs($acc0, $acc1, bp.add($s * STRIPE_LEN), sec.add($s * SECRET_CONSUME_RATE));
            };
        }
        stripe!(0);
        stripe!(1);
        stripe!(2);
        stripe!(3);
        stripe!(4);
        stripe!(5);
        stripe!(6);
        stripe!(7);
        stripe!(8);
        stripe!(9);
        stripe!(10);
        stripe!(11);
        stripe!(12);
        stripe!(13);
        stripe!(14);
        stripe!(15);
    }};
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads/stores accept arbitrary pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn xxh3_128_long_avx2(data: &[u8]) -> u128 {
    debug_assert!(data.len() > MIDSIZE_MAX);
    let len = data.len();
    let ptr = data.as_ptr();
    let secret = DEFAULT_SECRET.0.as_ptr();
    // SAFETY: AVX2 is active, `len > MIDSIZE_MAX` (240 >= `STRIPE_LEN`), and
    // `DEFAULT_SECRET` is 192 bytes (`SECRET_DEFAULT_SIZE`).
    // - `acc_stripe_regs` and `scramble_regs` each load 64 bytes (two 32-byte
    //   AVX2 vectors) from their pointer arguments.
    // - Full blocks: `nb_blocks = (len - 1) / BLOCK_LEN` leaves at least 1 byte
    //   remaining, so `nb_blocks * BLOCK_LEN < len` and every block stripe
    //   `block_ptr + s * STRIPE_LEN` (for `s in 0..16`) has 64 readable bytes.
    //   The corresponding secret offsets reach at most
    //   `15 * SECRET_CONSUME_RATE + STRIPE_LEN = 120 + 64 = 184 <= 192`.
    // - Remainder stripes: `nb_stripes = ((len - 1) - nb_blocks * BLOCK_LEN) / STRIPE_LEN < 16`,
    //   so `block_ptr + s * STRIPE_LEN + 64 <= ptr + len - 1 < ptr + len` and
    //   secret offsets stay within `15 * 8 + 64 = 184 <= 192`.
    // - Scramble secret: `secret_end = secret + (192 - 64)` has 64 readable bytes.
    // - Final stripe: `ptr + (len - 64)` is in bounds because `len > 240 >= 64`,
    //   and `secret + (192 - 64 - 7) = secret + 121` has `121 + 64 = 185 <= 192`
    //   readable bytes.
    let (acc0, acc1) = unsafe {
        let prime32 = _mm256_set1_epi32(PRIME32_1.cast_signed());
        let mut acc0 = _mm256_loadu_si256(INIT_ACC.as_ptr().cast::<__m256i>());
        let mut acc1 = _mm256_loadu_si256(INIT_ACC.as_ptr().add(4).cast::<__m256i>());
        let secret_end = secret.add(SECRET_DEFAULT_SIZE - STRIPE_LEN);

        let nb_blocks = (len - 1) / BLOCK_LEN;
        let mut block_ptr = ptr;
        for _ in 0..nb_blocks {
            acc_block_regs!(acc0, acc1, block_ptr, secret);
            (acc0, acc1) = scramble_regs(acc0, acc1, secret_end, prime32);
            block_ptr = block_ptr.add(BLOCK_LEN);
        }

        let nb_stripes = ((len - 1) - nb_blocks * BLOCK_LEN) / STRIPE_LEN;
        for s in 0..nb_stripes {
            (acc0, acc1) = acc_stripe_regs(acc0, acc1, block_ptr.add(s * STRIPE_LEN), secret.add(s * SECRET_CONSUME_RATE));
        }

        acc_stripe_regs(
            acc0,
            acc1,
            ptr.add(len - STRIPE_LEN),
            secret.add(SECRET_DEFAULT_SIZE - STRIPE_LEN - SECRET_LASTACC_START),
        )
    };

    let mut acc = [0u64; 8];
    // SAFETY: `acc` is 64 bytes and AVX2 is active.
    unsafe {
        _mm256_storeu_si256(acc.as_mut_ptr().cast::<__m256i>(), acc0);
        _mm256_storeu_si256(acc.as_mut_ptr().add(4).cast::<__m256i>(), acc1);
    }
    finalize_accs_128(&acc, len as u64)
}

/// Hashes long inputs with AVX2 XXH3-128 when available.
///
/// Uses runtime-dispatched AVX2 on `x86_64` when `data.len() > 240` and AVX2 is
/// supported; returns `None` otherwise so callers can delegate to the fallback
/// implementation.
#[inline]
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn try_xxh3_128_long(data: &[u8]) -> Option<u128> {
    if data.len() > MIDSIZE_MAX && crate::search::avx2_available() {
        // SAFETY: AVX2 support verified and `data.len() > 240`.
        return Some(unsafe { xxh3_128_long_avx2(data) });
    }
    None
}

/// Hashes long inputs with AVX2 XXH3-128 when available.
///
/// Always returns `None` on targets other than `x86_64` (including 32-bit x86),
/// so the caller uses its fallback implementation.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
#[must_use]
pub fn try_xxh3_128_long(_: &[u8]) -> Option<u128> {
    None
}

/// Whether runtime-dispatched AVX2 XXH3 acceleration is available on this `x86_64` host.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn avx2_xxh3_available() -> bool {
    crate::search::avx2_available()
}

/// AVX2 XXH3 acceleration is compiled only for `x86_64`; all other targets
/// (including 32-bit x86) return `false` and use the caller's fallback.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
#[must_use]
pub fn avx2_xxh3_available() -> bool {
    false
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads/stores accept arbitrary pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn consume_stripes_avx2(acc: &mut [u64; 8], nb_stripes_so_far: &mut usize, mut ptr: *const u8, mut nb_stripes: usize) {
    let secret = DEFAULT_SECRET.0.as_ptr();
    // SAFETY: AVX2 is active, `DEFAULT_SECRET` has 192 bytes, and caller guarantees
    // `ptr` has `nb_stripes * 64` readable bytes.
    unsafe {
        let secret_end = secret.add(SECRET_DEFAULT_SIZE - STRIPE_LEN);
        let prime32 = _mm256_set1_epi32(PRIME32_1.cast_signed());
        let mut acc0 = _mm256_loadu_si256(acc.as_ptr().cast::<__m256i>());
        let mut acc1 = _mm256_loadu_si256(acc.as_ptr().add(4).cast::<__m256i>());
        let mut so_far = *nb_stripes_so_far;

        if so_far != 0 {
            let to_block_end = STRIPES_PER_BLOCK - so_far;
            if nb_stripes >= to_block_end {
                for s in so_far..STRIPES_PER_BLOCK {
                    (acc0, acc1) = acc_stripe_regs(acc0, acc1, ptr, secret.add(s * SECRET_CONSUME_RATE));
                    ptr = ptr.add(STRIPE_LEN);
                }
                (acc0, acc1) = scramble_regs(acc0, acc1, secret_end, prime32);
                nb_stripes -= to_block_end;
                so_far = 0;
            }
        }

        while nb_stripes >= STRIPES_PER_BLOCK {
            acc_block_regs!(acc0, acc1, ptr, secret);
            (acc0, acc1) = scramble_regs(acc0, acc1, secret_end, prime32);
            ptr = ptr.add(BLOCK_LEN);
            nb_stripes -= STRIPES_PER_BLOCK;
        }

        for i in 0..nb_stripes {
            let s = so_far + i;
            (acc0, acc1) = acc_stripe_regs(acc0, acc1, ptr.add(i * STRIPE_LEN), secret.add(s * SECRET_CONSUME_RATE));
        }
        so_far += nb_stripes;

        _mm256_storeu_si256(acc.as_mut_ptr().cast::<__m256i>(), acc0);
        _mm256_storeu_si256(acc.as_mut_ptr().add(4).cast::<__m256i>(), acc1);
        *nb_stripes_so_far = so_far;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[expect(clippy::cast_ptr_alignment, reason = "AVX2 unaligned loads/stores accept arbitrary pointers")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn finalize_stream_avx2(
    acc: &[u64; 8],
    nb_stripes_so_far: usize,
    buf: &[u8; INTERNAL_BUF_LEN],
    buf_len: usize,
    total_len: u64,
) -> u128 {
    let mut local_acc = *acc;
    let mut so_far = nb_stripes_so_far;
    let full_stripes = (buf_len - 1) / STRIPE_LEN;
    if full_stripes > 0 {
        // SAFETY: `full_stripes * 64 < buf_len <= 256` and AVX2 is active.
        unsafe {
            consume_stripes_avx2(&mut local_acc, &mut so_far, buf.as_ptr(), full_stripes);
        }
    }

    let last_stripe: [u8; STRIPE_LEN];
    let last_ptr = if buf_len >= STRIPE_LEN {
        // SAFETY: caller guarantees `buf_len <= INTERNAL_BUF_LEN`, so `buf_len - STRIPE_LEN` is within `buf`.
        unsafe { buf.as_ptr().add(buf_len - STRIPE_LEN) }
    } else {
        // Per the upstream XXH3 long-input overlapping final-stripe rule, the
        // final accumulation must hash the last 64 bytes of the stream rather
        // than a padded remainder. `Avx2Xxh3::update` consumes full 256-byte
        // buffers in place and only overwrites `buf[..buf_len]` with a short
        // remainder (and leaves at least 64 bytes when consuming input
        // directly), so `buf[INTERNAL_BUF_LEN - from_tail..]` still holds the
        // immediately preceding stream bytes.
        let mut tmp = [0u8; STRIPE_LEN];
        let from_tail = STRIPE_LEN - buf_len;
        tmp[..from_tail].copy_from_slice(&buf[INTERNAL_BUF_LEN - from_tail..INTERNAL_BUF_LEN]);
        tmp[from_tail..].copy_from_slice(&buf[..buf_len]);
        last_stripe = tmp;
        last_stripe.as_ptr()
    };

    let secret = DEFAULT_SECRET.0.as_ptr();
    // SAFETY: `last_ptr` points to 64 readable bytes and AVX2 is active.
    unsafe {
        let acc0 = _mm256_loadu_si256(local_acc.as_ptr().cast::<__m256i>());
        let acc1 = _mm256_loadu_si256(local_acc.as_ptr().add(4).cast::<__m256i>());
        let (acc0, acc1) = acc_stripe_regs(
            acc0,
            acc1,
            last_ptr,
            secret.add(SECRET_DEFAULT_SIZE - STRIPE_LEN - SECRET_LASTACC_START),
        );
        _mm256_storeu_si256(local_acc.as_mut_ptr().cast::<__m256i>(), acc0);
        _mm256_storeu_si256(local_acc.as_mut_ptr().add(4).cast::<__m256i>(), acc1);
    }

    finalize_accs_128(&local_acc, total_len)
}

/// Streaming AVX2 XXH3-128 state for `x86_64` hosts with AVX2.
///
/// For streams whose total length stays `<= 240` bytes, [`Self::digest128_long`]
/// returns `Err(short_bytes)` so the caller hashes the buffered slice directly.
#[repr(align(32))]
#[cfg(target_arch = "x86_64")]
pub struct Avx2Xxh3 {
    acc: [u64; 8],
    buf: [u8; INTERNAL_BUF_LEN],
    buf_len: usize,
    nb_stripes: usize,
    total_len: u64,
}

#[inline]
#[cfg(any(test, target_arch = "x86_64"))]
fn buffer_xxh3_update(input: &[u8], buffer: &mut [u8; INTERNAL_BUF_LEN], buffered: &mut usize, total_len: &mut u64) -> bool {
    *total_len += input.len() as u64;
    if *buffered + input.len() > INTERNAL_BUF_LEN {
        return false;
    }
    buffer[*buffered..*buffered + input.len()].copy_from_slice(input);
    *buffered += input.len();
    true
}

#[cfg(target_arch = "x86_64")]
impl Avx2Xxh3 {
    /// Create a fresh streaming hasher, returning `None` when
    /// [`avx2_xxh3_available`] is false.
    #[inline]
    #[must_use]
    pub fn new() -> Option<Self> {
        if !avx2_xxh3_available() {
            return None;
        }
        Some(Self {
            acc: INIT_ACC,
            buf: [0u8; INTERNAL_BUF_LEN],
            buf_len: 0,
            nb_stripes: 0,
            total_len: 0,
        })
    }

    /// Feed `input` into the hasher.
    #[inline]
    pub fn update(&mut self, input: &[u8]) {
        if buffer_xxh3_update(input, &mut self.buf, &mut self.buf_len, &mut self.total_len) {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let mut input = input;
            debug_assert!(crate::search::avx2_available());
            if self.buf_len > 0 {
                let take = INTERNAL_BUF_LEN - self.buf_len;
                self.buf[self.buf_len..INTERNAL_BUF_LEN].copy_from_slice(&input[..take]);
                input = &input[take..];
                // SAFETY: AVX2 is available and `self.buf` has 256 bytes (4 stripes).
                unsafe {
                    consume_stripes_avx2(
                        &mut self.acc,
                        &mut self.nb_stripes,
                        self.buf.as_ptr(),
                        INTERNAL_BUF_LEN / STRIPE_LEN,
                    );
                }
                self.buf_len = 0;
            }
            if input.len() > INTERNAL_BUF_LEN {
                let nb_stripes = (input.len() - STRIPE_LEN) / STRIPE_LEN;
                let consumed = nb_stripes * STRIPE_LEN;
                // SAFETY: AVX2 is available and `consumed <= input.len() - 64`.
                unsafe {
                    consume_stripes_avx2(&mut self.acc, &mut self.nb_stripes, input.as_ptr(), nb_stripes);
                }
                input = &input[consumed..];
            }
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    /// Returns the XXH3-128 digest for a long stream.
    ///
    /// Finalizes streams with `total_len > 240` bytes into `Ok(digest)`. When
    /// `total_len <= 240`, returns `Err(buffered_bytes)` so the caller can hash
    /// the slice with the short-input fallback path.
    #[inline]
    pub fn digest128_long(&self) -> Result<u128, &[u8]> {
        if self.total_len <= MIDSIZE_MAX as u64 {
            return Err(&self.buf[..self.buf_len]);
        }
        #[cfg(target_arch = "x86_64")]
        {
            if self.total_len <= INTERNAL_BUF_LEN as u64 {
                // SAFETY: AVX2 is available and `240 < buf_len <= 256`.
                return Ok(unsafe { xxh3_128_long_avx2(&self.buf[..self.buf_len]) });
            }
            // SAFETY: AVX2 is available and `total_len > 256`, so `1 <= buf_len <= 256`.
            Ok(unsafe { finalize_stream_avx2(&self.acc, self.nb_stripes, &self.buf, self.buf_len, self.total_len) })
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl fmt::Debug for Avx2Xxh3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(core::any::type_name::<Self>())
            .field("total_len", &self.total_len)
            .field("buf_len", &self.buf_len)
            .field("nb_stripes", &self.nb_stripes)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod focused_tests;
