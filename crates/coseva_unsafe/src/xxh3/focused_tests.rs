// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::vec::Vec;

#[cfg(target_arch = "x86_64")]
use super::Avx2Xxh3;
use super::{avx2_xxh3_available, try_xxh3_128_long};

#[test]
fn portable_stream_buffer_appends_across_all_boundaries_and_retains_full_buffers() {
    let input: Vec<_> = (0_u8..=250).cycle().take(257).collect();
    for split in [0, 1, 63, 64, 127, 128, 239, 240, 255, 256] {
        let mut buffer = [0xa5; 256];
        let mut buffered = 0;
        let mut total = 0;
        assert!(super::buffer_xxh3_update(&input[..split], &mut buffer, &mut buffered, &mut total,));
        assert_eq!(buffered, split);
        assert_eq!(total, split as u64);
        assert_eq!(&buffer[..split], &input[..split]);
        assert!(buffer[split..].iter().all(|&b| b == 0xa5));
        assert!(super::buffer_xxh3_update(
            &input[split..256],
            &mut buffer,
            &mut buffered,
            &mut total,
        ));
        assert_eq!(buffered, 256);
        assert_eq!(total, 256);
        assert_eq!(buffer, input[..256]);
        assert!(super::buffer_xxh3_update(b"", &mut buffer, &mut buffered, &mut total,));
        assert_eq!(buffered, 256);
        assert_eq!(total, 256);
        assert_eq!(buffer, input[..256]);
        assert!(!super::buffer_xxh3_update(&input[256..], &mut buffer, &mut buffered, &mut total,));
        assert_eq!(total, 257);
        assert_eq!(buffered, 256);
        assert_eq!(buffer, input[..256]);
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn short_streams_return_the_original_buffer_for_fallback() {
    if !native_avx2() {
        return;
    }
    let input: Vec<u8> = (0..240).collect();
    for len in [0, 1, 63, 64, 127, 128, 239, 240] {
        assert_eq!(try_xxh3_128_long(&input[..len]), None);
        for chunk in [1, 7, 64, 240] {
            let mut hasher = Avx2Xxh3::new().expect("AVX2 was checked above");
            hasher.update(b"");
            for bytes in input[..len].chunks(chunk) {
                hasher.update(bytes);
                hasher.update(b"");
            }
            assert_eq!(hasher.digest128_long(), Err(&input[..len]));
        }
    }
}

fn native_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[test]
fn dispatch_reports_cpu_support_and_declines_without_an_avx2_backend() {
    assert_eq!(avx2_xxh3_available(), native_avx2());
    if native_avx2() {
        return;
    }
    let input: Vec<_> = (0_u8..=250).cycle().take(4096).collect();
    for len in [0, 1, 240, 241, 257, 4096] {
        assert_eq!(try_xxh3_128_long(&input[..len]), None, "len={len}");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn xxh3_dispatch_matches_cpu_support_and_buffered_updates_preserve_fallback_bytes() {
    assert_eq!(avx2_xxh3_available(), native_avx2());
    if !native_avx2() {
        return;
    }
    let bytes: Vec<_> = (0_u8..=250).cycle().take(256).collect();
    for split in [0, 1, 63, 64, 127, 128, 239, 240, 255, 256] {
        let mut hasher = Avx2Xxh3::new().expect("AVX2 was checked above");
        hasher.update(&bytes[..split]);
        assert_eq!(hasher.total_len, split as u64);
        assert_eq!(hasher.buf_len, split);
        assert_eq!(&hasher.buf[..split], &bytes[..split]);
        hasher.update(&bytes[split..]);
        assert_eq!(hasher.total_len, 256);
        assert_eq!(hasher.buf_len, 256);
        assert_eq!(&hasher.buf[..], bytes);
        hasher.update(b"");
        assert_eq!(hasher.total_len, 256);
        assert_eq!(hasher.buf_len, 256);
        assert_eq!(hasher.digest128_long(), try_xxh3_128_long(&bytes).ok_or(&[][..]));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn debug_formats_streaming_hasher_counters_without_dumping_raw_input() {
    if !native_avx2() {
        return;
    }
    let mut hasher = Avx2Xxh3::new().expect("AVX2 was checked above");
    hasher.update(b"secret-payload-bytes");
    let rendered = alloc::format!("{hasher:?}");
    assert!(rendered.contains("total_len: 20"));
    assert!(rendered.contains("buf_len: 20"));
    assert!(rendered.contains("nb_stripes: 0"));
    assert!(!rendered.contains("secret-payload-bytes"));
}
#[cfg(target_arch = "x86_64")]
#[test]
fn long_hashes_match_independent_xxhash_known_answers_for_all_chunk_shapes() {
    if !native_avx2() {
        return;
    }
    // XXH3_128bits from libxxhash, for bytes cycling through 0..=250.
    let answers = [
        (241, 0x1da1_cb61_bcb8_a2a1_02e8_cd95_421c_6d02),
        (255, 0x6565_2759_c081_c563_0741_91ba_f9c4_9567),
        (256, 0x96c3_6c85_d00e_5bc5_44f5_d90d_acde_463a),
        (257, 0x8c65_0dc0_594a_e281_88fc_3f79_34a6_c9be),
        (511, 0xe8d4_474e_cc01_a76b_455c_ffca_2755_aa1e),
        (512, 0x5884_ea91_ad71_02d7_5c02_1aac_1395_4143),
        (1023, 0x4325_711b_0ed4_d742_d3d9_1d80_ac49_5685),
        (1024, 0xd0ac_1f7b_93bf_57b9_e5d7_8baf_a45b_2aa5),
        (1025, 0x2882_ebca_04ec_915c_e95c_4228_8f28_186e),
        (2049, 0x39a5_4bc9_3f74_921b_6c96_00c0_e506_e2ae),
        (4097, 0x0f77_b4bc_73e3_337d_b69d_29f1_7d48_293f),
    ];
    let input: Vec<_> = (0_u8..=250).cycle().take(4098).collect();
    for (len, expected) in answers {
        assert_eq!(try_xxh3_128_long(&input[..len]), Some(expected));
        for chunk in [1, 7, 63, 64, 65, 127, 255, 256, 257, 1024, 4097] {
            let mut hasher = Avx2Xxh3::new().expect("AVX2 was checked above");
            for bytes in input[..len].chunks(chunk) {
                hasher.update(bytes);
                hasher.update(b"");
            }
            assert_eq!(hasher.digest128_long(), Ok(expected), "len={len} chunk={chunk}");
            assert_eq!(hasher.digest128_long(), Ok(expected));
            hasher.update(&input[len..=len]);
            assert_eq!(hasher.digest128_long().ok(), try_xxh3_128_long(&input[..=len]));
        }
    }
}
