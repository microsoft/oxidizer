// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Steady-state typed decoding into reusable heap-backed fields.
//!
//! Setup verifies content replacement across two distinct same-width rows and
//! consumes one warm-up row after pre-growing the `String` and `Vec<u8>`
//! fields. The measured region then decodes 1,000 rows, at widths 6 and 200,
//! without replacing either allocation.
//!
//! Each case carries a Callgrind Ir hard limit set 2% above its recorded
//! baseline. Re-measure the limits after toolchain, Valgrind, or gungraun
//! upgrades.

#![expect(
    unreachable_pub,
    clippy::unnecessary_wraps,
    reason = "Gungraun makes each `gungraun_config` a `pub` `Option` accessor in a private module"
)]
#![expect(long_running_const_eval, reason = "the benchmark corpora are deliberately compile-time constants")]
#![expect(
    clippy::large_stack_arrays,
    clippy::large_stack_frames,
    reason = "const evaluation builds static benchmark corpora, not runtime stack arrays"
)]

use coseva::config::{Headers, ParseOptions};
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use gungraun::{Callgrind, EventKind, LibraryBenchmarkConfig};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const DECODE_INTO: &str = "decode_into";

const ROWS: usize = 1_000;
const VALUE_LEN: usize = 5;

const fn value(index: usize) -> u64 {
    (10_000 + index * 137) as u64
}

#[derive(CsvDecode)]
struct Reused(String, Vec<u8>);

type State = (SliceReader<'static, Csv>, Reused);

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn drop_it<T>(value: T) {
    drop(value);
}

/// Verify outside timing that `decode_into` overwrites both reused buffers with
/// the expected bytes across two distinct, same-width rows.
fn verify_reuse() {
    let mut parser = SliceReader::<Csv>::new(b"10000,10137\n20000,20137\n", options()).expect("invalid benchmark config");
    let mut output = Reused(String::with_capacity(VALUE_LEN), Vec::with_capacity(VALUE_LEN));
    let mut first = parser.next_line().expect("benchmark input failed").expect("first verification row");
    first.decode_into(&mut output).expect("benchmark input failed");
    assert_eq!(output.0, "10000", "first row did not populate reused String");
    assert_eq!(output.1, b"10137", "first row did not populate reused Vec<u8>");

    let mut second = parser
        .next_line()
        .expect("benchmark input failed")
        .expect("second verification row");
    second.decode_into(&mut output).expect("benchmark input failed");
    assert_eq!(output.0, "20000", "second row did not replace reused String");
    assert_eq!(output.1, b"20137", "second row did not replace reused Vec<u8>");
}

/// Assert the timed aggregate decoded byte length across all measured rows.
///
/// This validates row progress and decoded field widths inside the measured
/// region; exact content replacement is verified outside timing by
/// [`verify_reuse`].
fn check(total: u64) -> u64 {
    let expected = ROWS as u64 * (VALUE_LEN * 2) as u64;
    assert_eq!(total, expected, "typed decode aggregate byte length mismatched");
    total
}

macro_rules! width {
    ($module:ident, $columns:literal) => {
        mod $module {
            use std::hint::black_box;

            use coseva::format::Csv;
            use coseva::stream::adapters::SliceReader;

            use crate::{ROWS, Reused, State, VALUE_LEN, check, options, value, verify_reuse};

            const COLUMNS: usize = $columns;
            const ROW_LEN: usize = COLUMNS * (VALUE_LEN + 1);

            const fn row() -> [u8; ROW_LEN] {
                let mut out = [0_u8; ROW_LEN];
                let mut column = 0;
                while column < COLUMNS {
                    let base = column * (VALUE_LEN + 1);
                    let mut remaining = value(column);
                    let mut digit = VALUE_LEN;
                    while digit > 0 {
                        digit -= 1;
                        out[base + digit] = b'0' + (remaining % 10) as u8;
                        remaining /= 10;
                    }
                    out[base + VALUE_LEN] = if column + 1 == COLUMNS { b'\n' } else { b',' };
                    column += 1;
                }
                out
            }

            const ROW: [u8; ROW_LEN] = row();

            const fn corpus() -> [u8; ROW_LEN * (ROWS + 1)] {
                let mut out = [0_u8; ROW_LEN * (ROWS + 1)];
                let mut index = 0;
                while index < out.len() {
                    out[index] = ROW[index % ROW_LEN];
                    index += 1;
                }
                out
            }

            static CORPUS: [u8; ROW_LEN * (ROWS + 1)] = corpus();

            pub(super) fn state() -> State {
                verify_reuse();
                let mut parser =
                    SliceReader::<Csv>::new(&CORPUS, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
                let mut output = Reused(String::with_capacity(VALUE_LEN), Vec::with_capacity(VALUE_LEN));
                let mut warmup = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                    .expect("warm-up row");
                warmup
                    .decode_into(&mut output)
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                (parser, output)
            }

            pub(super) fn decode(state: State) -> (u64, SliceReader<'static, Csv>, Reused) {
                let (mut parser, mut output) = state;
                let mut total = 0_u64;
                while let Some(mut line) = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                {
                    line.decode_into(&mut output)
                        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                    total = total.wrapping_add((output.0.len() + output.1.len()) as u64);
                }
                (black_box(check(total)), parser, output)
            }
        }
    };
}

width!(narrow, 6);
width!(wide, 200);

// Hard limits are the measured Callgrind Ir baselines plus 2%.
#[apply(benchmark!)]
#[metabench::benchmark(
    NARROW_DECODE_INTO,
    DECODE_INTO,
    "narrow_decode_into",
    gungraun_config = LibraryBenchmarkConfig::default().tool_override(
        Callgrind::default().hard_limits([(EventKind::Ir, 536_112)])
    ),
    gungraun_setup = narrow::state,
    gungraun_teardown = drop_it
)]
fn narrow_decode_into(state: State) -> (u64, SliceReader<'static, Csv>, Reused) {
    narrow::decode(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(
    WIDE_DECODE_INTO,
    DECODE_INTO,
    "wide_decode_into",
    gungraun_config = LibraryBenchmarkConfig::default().tool_override(
        Callgrind::default().hard_limits([(EventKind::Ir, 3_085_830)])
    ),
    gungraun_setup = wide::state,
    gungraun_teardown = drop_it
)]
fn wide_decode_into(state: State) -> (u64, SliceReader<'static, Csv>, Reused) {
    wide::decode(state)
}

suite!(NARROW_DECODE_INTO, WIDE_DECODE_INTO);
