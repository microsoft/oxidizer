// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Quoting predicates and unquoted escaping across field widths.
//!
//! Emission asks a quoting predicate of every field it writes. The default
//! `FormatOptions::CSV` dialect with necessary quoting uses `needs_csv_quotes`,
//! whose needles are constants. Every other dialect uses `needs_quotes`. The
//! `newline_dispatch` and `byte_dispatch` cases exercise that general predicate
//! for a non-first field using the CSV dialect with only the record ending
//! varied (`RecordEnding::Newline` for the four-needle scan and
//! `RecordEnding::Byte(b';')` for the three-needle scan). `csv_dispatch` calls
//! `needs_csv_quotes` directly.
//!
//! The width sweeps scan 1,000 fields that need no quotes so every scan reaches
//! the field end (worst case). `quote_hit` puts a comma first, last, or nowhere
//! in 16-byte and 1,024-byte fields to measure early exit separately.
//! `escaping::scan` benchmarks the shipped `unquoted_escape` emitter on short,
//! long plain, and long dense fields.
//!
//! # Historical Callgrind baselines
//!
//! These measurements are historical and build-specific: they come from an
//! earlier `x86_64` AVX2/BMI2 build when the general predicate still split into
//! separate word-loop and SIMD-block arms at 32 bytes (producing the apparent
//! 32-byte crossover between `csv_dispatch` and `Newline` `dispatch` below) and
//! a bulk-copy unquoted-escape prototype was compared against the scalar
//! emitter. Today both `needs_csv_quotes` and `needs_quotes` delegate their
//! byte scans to the shared search kernels (`contains_any4` / `contains_any3`),
//! while `needs_quotes` also runs dialect-level checks (BOM, comment prefix,
//! and whitespace-padding rules) that the raw search kernels do not perform.
//! The table is kept solely as revision-scoped evidence rather than a live
//! comparison of raw search kernels.
//!
//! Callgrind Ir for 1,000 fields, `csv_dispatch` vs `Newline` `dispatch`:
//!
//! | Width | `csv_dispatch` | `Newline` `dispatch` |
//! |------:|---------------:|---------------------:|
//! | 8     |         30,054 |               37,058 |
//! | 16    |         47,054 |               60,058 |
//! | 24    |         80,054 |               89,058 |
//! | 32    |         66,360 |               52,361 |
//! | 64    |         81,360 |               67,361 |
//! | 128   |        111,360 |               97,361 |
//!
//! `quote_hit` Callgrind Ir for 1,000 fields:
//!
//! | Width | First comma | Last comma | No comma |
//! |------:|------------:|-----------:|---------:|
//! | 16    |      33,045 |     51,045 |   51,045 |
//! | 1,024 |      66,351 |    531,351 |  532,351 |
//!
//! Historical escaping evaluation: an isolated bulk-copy prototype improved
//! sparse 1,024-byte microbenchmarks (11,465,221 to 4,485,219 Ir) but regressed
//! whole-emitter short records (`escape_unquoted` rose from 769,973 to 790,601
//! Ir), so production retains the shipped scalar unquoted-escape path.

use std::hint::black_box;
use std::num::NonZeroUsize;

use coseva::benchmark::{needs_csv_quotes, needs_quotes, unquoted_escape};
use coseva::config::RecordEnding;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const QUOTING: &str = "quoting";
const ESCAPING: &str = "escaping";

const FIELDS: usize = 1_000;

/// Use a semicolon ending to exercise the three-needle scan.
///
/// `RecordEnding::Newline` and `RecordEnding::CrLf` both scan for `\n` and
/// `\r`, so only a `Byte` ending reaches the three-needle predicate.
const BYTE_ENDING: RecordEnding = RecordEnding::Byte(b';');

const W8: usize = 8;
const W16: usize = 16;
const W24: usize = 24;
const W32: usize = 32;
const W64: usize = 64;
const W128: usize = 128;

const ESCAPE_EVERY_SHORT: NonZeroUsize = NonZeroUsize::new(8).expect("nonzero interval");
const ESCAPE_EVERY_PLAIN: NonZeroUsize = NonZeroUsize::new(1024).expect("nonzero interval");
const ESCAPE_EVERY_DENSE: NonZeroUsize = NonZeroUsize::new(2).expect("nonzero interval");

/// `FIELDS` fields of `width` bytes, back to back, none of them needing quotes.
///
/// The filler cycles through letters and digits, so it holds no delimiter,
/// quote, newline or carriage return under any of the dialects measured here
/// and every scan therefore reads its whole field.
fn corpus(width: usize) -> (usize, Vec<u8>) {
    const FILLER: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let bytes = (0..width * FIELDS).map(|index| FILLER[index % FILLER.len()]).collect();
    (width, bytes)
}

fn drop_it(input: (usize, Vec<u8>)) {
    drop(input);
}

/// Scan every field and assert that none needs quoting.
///
/// Using an all-unquoted corpus ensures an early-stopping scan cannot masquerade
/// as a valid benchmark result.
fn sweep((width, bytes): (usize, Vec<u8>), scan: impl Fn(&[u8]) -> bool) -> (usize, Vec<u8>) {
    let quoted = bytes.chunks_exact(width).filter(|field| scan(field)).count();
    assert_eq!(quoted, 0, "benchmark corpus must not need quoting");
    black_box((width, bytes))
}

macro_rules! width_sweep_case {
    ($id:ident, $name:ident, $label:literal, $scan:expr) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($id, QUOTING, $label)]
        #[bench::w1(args = (1), setup = corpus, teardown = drop_it)]
        #[bench::w3(args = (3), setup = corpus, teardown = drop_it)]
        #[bench::w5(args = (5), setup = corpus, teardown = drop_it)]
        #[bench::w7(args = (7), setup = corpus, teardown = drop_it)]
        #[bench::w9(args = (9), setup = corpus, teardown = drop_it)]
        #[bench::w11(args = (11), setup = corpus, teardown = drop_it)]
        #[bench::w13(args = (13), setup = corpus, teardown = drop_it)]
        #[bench::w15(args = (15), setup = corpus, teardown = drop_it)]
        #[bench::w17(args = (17), setup = corpus, teardown = drop_it)]
        #[bench::w19(args = (19), setup = corpus, teardown = drop_it)]
        #[bench::w21(args = (21), setup = corpus, teardown = drop_it)]
        #[bench::w23(args = (23), setup = corpus, teardown = drop_it)]
        #[bench::w25(args = (25), setup = corpus, teardown = drop_it)]
        #[bench::w27(args = (27), setup = corpus, teardown = drop_it)]
        #[bench::w29(args = (29), setup = corpus, teardown = drop_it)]
        #[bench::w31(args = (31), setup = corpus, teardown = drop_it)]
        #[bench::w8(args = (W8), setup = corpus, teardown = drop_it)]
        #[bench::w16(args = (W16), setup = corpus, teardown = drop_it)]
        #[bench::w24(args = (W24), setup = corpus, teardown = drop_it)]
        #[bench::w32(args = (W32), setup = corpus, teardown = drop_it)]
        #[bench::w64(args = (W64), setup = corpus, teardown = drop_it)]
        #[bench::w128(args = (W128), setup = corpus, teardown = drop_it)]
        fn $name(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
            sweep(input, $scan)
        }
    };
}

width_sweep_case!(NEWLINE_DISPATCH, newline_dispatch, "newline_dispatch", |field| needs_quotes(
    RecordEnding::Newline,
    field
));
width_sweep_case!(BYTE_DISPATCH, byte_dispatch, "byte_dispatch", |field| needs_quotes(
    BYTE_ENDING,
    field
));
width_sweep_case!(CSV_DISPATCH, csv_dispatch, "csv_dispatch", needs_csv_quotes);

fn quote_hit_input(width: usize, position: usize) -> (usize, Vec<u8>, usize) {
    let (_, mut bytes) = corpus(width);
    for field in bytes.chunks_exact_mut(width) {
        if let Some(byte) = field.get_mut(position) {
            *byte = b',';
        }
    }
    (width, bytes, usize::from(position < width) * FIELDS)
}

#[apply(benchmark!)]
#[metabench::benchmark(QUOTE_HIT, QUOTING, "quote_hit")]
#[bench::first_16(args = (16, 0), setup = quote_hit_input, teardown = drop)]
#[bench::last_16(args = (16, 15), setup = quote_hit_input, teardown = drop)]
#[bench::absent_16(args = (16, 16), setup = quote_hit_input, teardown = drop)]
#[bench::first_1024(args = (1024, 0), setup = quote_hit_input, teardown = drop)]
#[bench::last_1024(args = (1024, 1023), setup = quote_hit_input, teardown = drop)]
#[bench::absent_1024(args = (1024, 1024), setup = quote_hit_input, teardown = drop)]
fn quote_hit(input: (usize, Vec<u8>, usize)) -> (usize, Vec<u8>, usize) {
    let (width, bytes, expected) = &input;
    let actual = bytes.chunks_exact(*width).filter(|field| needs_csv_quotes(field)).count();
    assert_eq!(actual, *expected);
    black_box(input)
}

type Escaping = (Vec<u8>, Vec<u8>, Vec<u8>);

fn escaping(width: usize, escape_every: NonZeroUsize) -> Escaping {
    let interval = escape_every.get();
    let input: Vec<u8> = (0..width).map(|index| if index % interval == 0 { b'\\' } else { b'x' }).collect();
    let expected = input
        .iter()
        .flat_map(|&byte| [Some(byte), (byte == b'\\').then_some(byte)])
        .flatten()
        .collect();
    (input, Vec::with_capacity(width * 2), expected)
}

fn escape_fields((input, mut output, expected): Escaping) -> Escaping {
    for _ in 0..FIELDS {
        output.clear();
        unquoted_escape(&mut output, black_box(&input));
        black_box(&output);
    }
    assert_eq!(output, expected);
    (input, output, expected)
}

#[apply(benchmark!)]
#[metabench::benchmark(ESCAPE_SCAN, ESCAPING, "scan")]
#[bench::short(args = (16, ESCAPE_EVERY_SHORT), setup = escaping, teardown = drop)]
#[bench::long_plain(args = (1024, ESCAPE_EVERY_PLAIN), setup = escaping, teardown = drop)]
#[bench::long_dense(args = (1024, ESCAPE_EVERY_DENSE), setup = escaping, teardown = drop)]
fn escape_scan(input: Escaping) -> Escaping {
    escape_fields(input)
}

suite!(NEWLINE_DISPATCH, BYTE_DISPATCH, CSV_DISPATCH, QUOTE_HIT, ESCAPE_SCAN,);
