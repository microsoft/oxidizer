// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scalar-vs-dispatched differential benchmarks for SIMD scanners (`B8`), plus an
//! ASCII-only conversion comparison (`ascii_str` reduction + unchecked conversion
//! versus `is_ascii()` + checked `from_utf8()`).

use core::str::from_utf8;
use std::hint::black_box;

use criterion::Criterion;
use http_headers_simd::benchmarking::{all_base64_alphabet_scalar, scan_byte_range_set_scalar};
use http_headers_simd::{all_base64_alphabet, ascii_str, eq_ignore_ascii_case, find_either, scan_byte_range_set};

const GROUP: &str = "http_headers_simd_differential/scanners";

static BASE64_16: [u8; 16] = *b"YWJjZGVmZ2hpamts";
static BASE64_64: [u8; 64] = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
static RANGE_LINE: &[u8] = b"bytes=0-499, 1000-1499";
const RANGE_PAYLOAD_START: usize = b"bytes=".len();
static DELIM_64: [u8; 64] = *b"application/vnd.example.resource+json;charset=utf-8;version=2025";
static EQ_LEFT_64: [u8; 64] = *b"x-custom-forwarded-authentication-context-identifier-header-name";
static EQ_RIGHT_64: [u8; 64] = *b"X-Custom-Forwarded-Authentication-Context-Identifier-Header-Name";

#[metabench::benchmark(BASE64_16_DISPATCHED, GROUP, "base64_16_dispatched")]
fn base64_16_dispatched() -> bool {
    black_box(all_base64_alphabet(black_box(&BASE64_16[..])))
}

#[metabench::benchmark(BASE64_16_SCALAR, GROUP, "base64_16_scalar")]
fn base64_16_scalar() -> bool {
    black_box(all_base64_alphabet_scalar(black_box(&BASE64_16[..])))
}

#[metabench::benchmark(BASE64_64_DISPATCHED, GROUP, "base64_64_dispatched")]
fn base64_64_dispatched() -> bool {
    black_box(all_base64_alphabet(black_box(&BASE64_64[..])))
}

#[metabench::benchmark(BASE64_64_SCALAR, GROUP, "base64_64_scalar")]
fn base64_64_scalar() -> bool {
    black_box(all_base64_alphabet_scalar(black_box(&BASE64_64[..])))
}

#[metabench::benchmark(RANGE_SET_DISPATCHED, GROUP, "range_set_dispatched")]
fn range_set_dispatched() -> bool {
    black_box(scan_byte_range_set(black_box(RANGE_LINE), black_box(RANGE_PAYLOAD_START)))
}

#[metabench::benchmark(RANGE_SET_SCALAR, GROUP, "range_set_scalar")]
fn range_set_scalar() -> bool {
    black_box(scan_byte_range_set_scalar(black_box(RANGE_LINE), black_box(RANGE_PAYLOAD_START)))
}

#[metabench::benchmark(FIND_EITHER_DISPATCHED, GROUP, "find_either_dispatched")]
fn find_either_dispatched() -> Option<usize> {
    black_box(find_either(black_box(&DELIM_64[..]), black_box(b';'), black_box(b',')))
}

#[metabench::benchmark(FIND_EITHER_SCALAR, GROUP, "find_either_scalar")]
fn find_either_scalar() -> Option<usize> {
    let bytes = black_box(&DELIM_64[..]);
    let a = black_box(b';');
    let b = black_box(b',');
    black_box(bytes.iter().position(|byte| *byte == a || *byte == b))
}

// ASCII-only conversion comparison: specialized `all_ascii` reduction followed by
// unchecked string construction (`ascii_str`, no runtime scanner dispatcher) versus
// `is_ascii()` followed by checked `from_utf8()`.
#[metabench::benchmark(ASCII_STR_REDUCTION, GROUP, "ascii_str_reduction")]
fn ascii_str_reduction() -> usize {
    black_box(ascii_str(black_box(&DELIM_64[..])).map_or(0, str::len))
}

#[metabench::benchmark(ASCII_STR_STD_IS_ASCII_UTF8, GROUP, "ascii_str_std_is_ascii_utf8")]
fn ascii_str_std_is_ascii_utf8() -> usize {
    let bytes = black_box(&DELIM_64[..]);
    black_box(bytes.is_ascii().then(|| from_utf8(bytes).ok()).flatten().map_or(0, str::len))
}

#[metabench::benchmark(EQ_IGNORE_ASCII_CASE_DISPATCHED, GROUP, "eq_ignore_ascii_case_dispatched")]
fn eq_ignore_ascii_case_dispatched() -> bool {
    black_box(eq_ignore_ascii_case(black_box(&EQ_LEFT_64[..]), black_box(&EQ_RIGHT_64[..])))
}

#[metabench::benchmark(EQ_IGNORE_ASCII_CASE_SCALAR, GROUP, "eq_ignore_ascii_case_scalar")]
fn eq_ignore_ascii_case_scalar() -> bool {
    black_box(black_box(&EQ_LEFT_64[..]).eq_ignore_ascii_case(black_box(&EQ_RIGHT_64[..])))
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group(GROUP);
    macro_rules! register {
        ($($id:ident => $fn:ident),+ $(,)?) => {
            $(
                group.bench_function($id.benchmark_name(), |bencher| bencher.iter($fn));
            )+
        };
    }
    register!(
        BASE64_16_DISPATCHED => base64_16_dispatched,
        BASE64_16_SCALAR => base64_16_scalar,
        BASE64_64_DISPATCHED => base64_64_dispatched,
        BASE64_64_SCALAR => base64_64_scalar,
        RANGE_SET_DISPATCHED => range_set_dispatched,
        RANGE_SET_SCALAR => range_set_scalar,
        FIND_EITHER_DISPATCHED => find_either_dispatched,
        FIND_EITHER_SCALAR => find_either_scalar,
        ASCII_STR_REDUCTION => ascii_str_reduction,
        ASCII_STR_STD_IS_ASCII_UTF8 => ascii_str_std_is_ascii_utf8,
        EQ_IGNORE_ASCII_CASE_DISPATCHED => eq_ignore_ascii_case_dispatched,
        EQ_IGNORE_ASCII_CASE_SCALAR => eq_ignore_ascii_case_scalar,
    );
    group.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [
        BASE64_16_DISPATCHED,
        BASE64_16_SCALAR,
        BASE64_64_DISPATCHED,
        BASE64_64_SCALAR,
        RANGE_SET_DISPATCHED,
        RANGE_SET_SCALAR,
        FIND_EITHER_DISPATCHED,
        FIND_EITHER_SCALAR,
        ASCII_STR_REDUCTION,
        ASCII_STR_STD_IS_ASCII_UTF8,
        EQ_IGNORE_ASCII_CASE_DISPATCHED,
        EQ_IGNORE_ASCII_CASE_SCALAR,
    ],
);
