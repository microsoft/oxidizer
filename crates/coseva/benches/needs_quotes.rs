// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The quoting predicates' two scans, at widths either side of the threshold.
//!
//! Emission asks a quoting predicate of every field it writes. The default
//! format with necessary quoting uses `needs_csv_quotes`, whose needles are
//! constants. Every other dialect uses `needs_quotes`, which picks one of two
//! implementations by field width: at and above `SIMD_QUOTING_SCAN_BYTES`, which
//! is 32, a SIMD block scan through `find3` or `find4`; below it, a
//! word-at-a-time loop covering eight bytes an iteration.
//! The threshold is a tuning decision, and until this suite existed nothing in
//! the repository could re-derive it — every quoting sentinel was a whole
//! document encode, where field widths are whatever the corpus happens to hold.
//!
//! So the `blocks` and `words` cases here call each arm directly, at every
//! width, including widths emission would never choose that arm at. Both are
//! correct everywhere, which is what makes the comparison possible. The
//! `dispatch` cases call `needs_quotes` as emission does for a dialect other
//! than the default one, and should track whichever arm the threshold selects.
//! The `Newline` cases scan for the default format's four bytes, so
//! `csv_dispatch`, which calls `needs_csv_quotes` as default emission does,
//! compares directly with them.
//!
//! The width sweeps scan 1,000 fields that need no quotes.
//! Each scan reaches the field end, which is the worst case.
//! A field that needs quotes exits at the first structural byte.
//!
//! Callgrind Ir for 1,000 fields, `Newline` (`find4`, four needles):
//!
//! | Width | `words` | `blocks` | `dispatch` | Blocks over words |
//! |------:|--------:|---------:|-----------:|------------------:|
//! | 8     |  44,062 |   59,048 |     37,058 |             1.34x |
//! | 16    |  75,062 |  107,048 |     60,058 |             1.43x |
//! | 24    | 106,062 |  155,048 |     89,058 |             1.46x |
//! | 32    | 137,062 |   51,350 |     52,361 |             0.37x |
//! | 64    | 261,062 |   66,350 |     67,361 |             0.25x |
//! | 128   | 509,062 |   96,350 |     97,361 |             0.19x |
//!
//! Callgrind Ir for 1,000 fields, `Byte(b';')` (`find3`, three needles):
//!
//! | Width | `words` | `blocks` | `dispatch` | Blocks over words |
//! |------:|--------:|---------:|-----------:|------------------:|
//! | 8     |  36,063 |   63,488 |     41,058 |             1.76x |
//! | 16    |  59,063 |  115,928 |     68,058 |             1.96x |
//! | 24    |  82,063 |  168,368 |     99,058 |             2.05x |
//! | 32    | 105,063 |   48,350 |     48,361 |             0.46x |
//! | 64    | 197,063 |   61,350 |     61,361 |             0.31x |
//! | 128   | 381,063 |   87,350 |     87,361 |             0.23x |
//!
//! The threshold is right, and the tables show it is not a tuning constant at
//! all. `blocks` does not approach `words` gradually and overtake it somewhere
//! in the middle: it is 1.3-2.1 times dearer at every width below 32 and 2.2-2.7
//! times cheaper the moment the width reaches 32, with a discontinuity between
//! the two rows — 155,048 to 51,350 under `Newline` — rather than a crossing.
//! That is `find` itself falling back to a byte-at-a-time scan when it has no
//! whole block to work on, so below 32 bytes the "SIMD" arm is not vectorized
//! and pays its block setup for nothing. 32 is therefore forced by the block
//! width, and the only threshold worth reconsidering would be a *higher* one —
//! which these numbers refute, since the block arm already wins by 2.2x at the
//! first width it can vectorize at.
//!
//! Above the threshold `blocks` grows at 0.41-0.47 instructions per byte
//! against `words` at 2.9-3.9, so the gap widens with width: 2.7x at 32 and
//! 5.3x at 128 under `Newline`. `find3` is cheaper than `find4` at every width
//! above the threshold, by 6-9%, which is the fourth needle costing what one
//! extra comparison per block should.
//!
//! `dispatch` tracks whichever arm the threshold picks, to within 2% above the
//! threshold. Below it, `dispatch` is consistently *cheaper* than the
//! `words` case measuring the same code — 37,058 against 44,062 at width 8 —
//! because the dispatching predicate derives its needle set from a constant
//! dialect and folds the record-ending test away, while the benchmarking
//! wrapper hands the arm a runtime flag it cannot. The effect is a few
//! instructions per field, an order of magnitude below the crossover it might
//! otherwise be mistaken for.
//!
//! Callgrind Ir for 1,000 fields, `csv_dispatch` (`needs_csv_quotes`):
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
//! `needs_csv_quotes` reads a field of up to 16 bytes as at most two words that
//! overlap, with no loop, so it is the cheaper predicate there. Longer fields
//! go through an out-of-line call to its word loop and block arm, and at 32
//! bytes and above that call costs about 14 instructions a field more than
//! `needs_quotes`. The call keeps the predicate small enough to inline into the
//! record loops, which saves more across a document. The comment on
//! `needs_csv_quotes` in `src/emit.rs` gives the measurement.
//!
//! The `quote_hit` cases put a comma first, last, or nowhere in 16-byte and
//! 1,024-byte fields. Each case checks how many fields require quotes.
//! They measure early exit separately from the clean-field width sweeps.
//!
//! | Width | First comma | Last comma | No comma |
//! |------:|------------:|-----------:|---------:|
//! | 16 | 33,045 | 51,045 | 51,045 |
//! | 1,024 | 66,351 | 531,351 | 532,351 |
//!
//! The escaping cases compare the scalar emitter with a bulk-copy prototype.
//! The prototype searches five structural bytes in one word scan and retains
//! a scalar fallback for dense fields. Constant-dialect microbenchmarks improve
//! sparse 1,024-byte fields from 11,465,221 to 4,485,219 instructions.
//! Dense fields improve from 39,461,289 to 37,968,287 instructions.
//!
//! Those isolated gains do not establish a whole-emitter improvement.
//! Enabling the prototype raises `escape_unquoted` from 769,973 to 790,601
//! instructions for 1,000 short records. Threshold, prefix, dispatch, and
//! inlining trials also regress that workload. Forced inlining reaches 885,567.
//! Production therefore retains scalar escaping. The checked prototype stays
//! benchmark-only so these results remain reproducible.
//! The final combined build costs 765,017 instructions for those short records.

use std::hint::black_box;

use coseva::benchmark::{needs_csv_quotes, needs_quotes, needs_quotes_blocks, needs_quotes_words, unquoted_escape};
use coseva::config::RecordEnding;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const QUOTING: &str = "quoting";
const ESCAPING: &str = "escaping";

const FIELDS: usize = 1_000;

/// The three-needle arm's dialect. `RecordEnding::Newline` and `CrLf` both scan
/// for `\n` *and* `\r`, so only a `Byte` ending reaches `find3`.
const BYTE_ENDING: RecordEnding = RecordEnding::Byte(b';');

const W8: usize = 8;
const W16: usize = 16;
const W24: usize = 24;
const W32: usize = 32;
const W64: usize = 64;
const W128: usize = 128;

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

/// Run `scan` over every field and assert none of them wanted quoting, so a
/// scan that stopped early cannot become a benchmark result.
fn sweep((width, bytes): (usize, Vec<u8>), scan: impl Fn(&[u8]) -> bool) -> (usize, Vec<u8>) {
    let quoted = bytes.chunks_exact(width).filter(|field| scan(field)).count();
    assert_eq!(quoted, 0, "benchmark corpus must not need quoting");
    black_box((width, bytes))
}

#[apply(benchmark!)]
#[metabench::benchmark(NEWLINE_DISPATCH, QUOTING, "newline_dispatch")]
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
fn newline_dispatch(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
    sweep(input, |field| needs_quotes(RecordEnding::Newline, field))
}

#[apply(benchmark!)]
#[metabench::benchmark(NEWLINE_BLOCKS, QUOTING, "newline_blocks")]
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
fn newline_blocks(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
    sweep(input, |field| needs_quotes_blocks(RecordEnding::Newline, field))
}

#[apply(benchmark!)]
#[metabench::benchmark(NEWLINE_WORDS, QUOTING, "newline_words")]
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
fn newline_words(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
    sweep(input, |field| needs_quotes_words(RecordEnding::Newline, field))
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_DISPATCH, QUOTING, "byte_dispatch")]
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
fn byte_dispatch(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
    sweep(input, |field| needs_quotes(BYTE_ENDING, field))
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_BLOCKS, QUOTING, "byte_blocks")]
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
fn byte_blocks(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
    sweep(input, |field| needs_quotes_blocks(BYTE_ENDING, field))
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_WORDS, QUOTING, "byte_words")]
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
fn byte_words(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
    sweep(input, |field| needs_quotes_words(BYTE_ENDING, field))
}

#[apply(benchmark!)]
#[metabench::benchmark(CSV_DISPATCH, QUOTING, "csv_dispatch")]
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
fn csv_dispatch(input: (usize, Vec<u8>)) -> (usize, Vec<u8>) {
    sweep(input, needs_csv_quotes)
}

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

fn escaping(width: usize, escape_every: usize) -> Escaping {
    let input: Vec<u8> = (0..width)
        .map(|index| if index % escape_every == 0 { b'\\' } else { b'x' })
        .collect();
    let expected = input
        .iter()
        .flat_map(|&byte| [Some(byte), (byte == b'\\').then_some(byte)])
        .flatten()
        .collect();
    (input, Vec::with_capacity(width * 2), expected)
}

fn escape_fields<const RUN_SCAN: bool>((input, mut output, expected): Escaping) -> Escaping {
    for _ in 0..FIELDS {
        output.clear();
        unquoted_escape::<RUN_SCAN>(&mut output, black_box(&input));
        black_box(&output);
    }
    assert_eq!(output, expected);
    (input, output, expected)
}

#[apply(benchmark!)]
#[metabench::benchmark(ESCAPE_SCAN, ESCAPING, "scan")]
#[bench::short(args = (16, 8), setup = escaping, teardown = drop)]
#[bench::long_plain(args = (1024, 1024), setup = escaping, teardown = drop)]
#[bench::long_dense(args = (1024, 2), setup = escaping, teardown = drop)]
fn escape_scan(input: Escaping) -> Escaping {
    escape_fields::<false>(input)
}

#[apply(benchmark!)]
#[metabench::benchmark(ESCAPE_RUNS, ESCAPING, "runs")]
#[bench::short(args = (16, 8), setup = escaping, teardown = drop)]
#[bench::long_plain(args = (1024, 1024), setup = escaping, teardown = drop)]
#[bench::long_dense(args = (1024, 2), setup = escaping, teardown = drop)]
fn escape_runs(input: Escaping) -> Escaping {
    escape_fields::<true>(input)
}

suite!(
    NEWLINE_DISPATCH,
    NEWLINE_BLOCKS,
    NEWLINE_WORDS,
    BYTE_DISPATCH,
    BYTE_BLOCKS,
    BYTE_WORDS,
    CSV_DISPATCH,
    QUOTE_HIT,
    ESCAPE_SCAN,
    ESCAPE_RUNS,
);
