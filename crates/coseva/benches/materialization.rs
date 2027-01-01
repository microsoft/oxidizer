// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Separates structural search from record materialization as row width grows.
//!
//! Every case processes the same 1,000 plain rows at widths 6, 20, 60, 128,
//! and 200. `scan_only` counts delimiters and record endings without building
//! fields. The other cases build a borrowed record, copy into a pre-grown
//! `ByteRecord`, or decode two positional integers after the full record has
//! been materialized. Every result is checked so a faster but incomplete scan
//! cannot become a benchmark result.
//!
//! Callgrind Ir for 1,000 rows, measured with rustc 1.100.1:
//!
//! | Width | Scan only | Borrowed  | Owned     | Typed     | Borrowed minus scan/row |
//! |------:|----------:|----------:|----------:|----------:|------------------------:|
//! | 6     | 56,594    | 310,058   | 498,387   | 496,056   | 253.5                   |
//! | 20    | 187,844   | 474,042   | 863,362   | 660,040   | 286.2                   |
//! | 60    | 562,844   | 1,002,040 | 2,162,873 | 1,188,038 | 439.2                   |
//! | 128   | 1,200,344 | 1,858,241 | 4,173,847 | 2,044,239 | 657.9                   |
//! | 200   | 1,875,344 | 2,798,298 | 6,477,762 | 2,984,296 | 923.0                   |
//!
//! The scan costs 50 instructions per 32-byte block, which is 9.4 per column
//! per row at widths 128 and 200. On the wide path, borrowed materialization
//! adds about 4.6 instructions per column per row on top of the scan at width
//! 200, and 3.7 for each column added between widths 128 and 200.

#![expect(
    unreachable_pub,
    reason = "Gungraun makes each `gungraun_config` a `pub` accessor in a private module"
)]

use std::hint::black_box;

use coseva::ByteRecord;
use coseva::config::{Headers, ParseOptions};
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use coseva_unsafe::span::{Source, Span, SpanSet};
use gungraun::{Callgrind, EventKind, LibraryBenchmarkConfig};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

#[path = "fixed_width.rs"]
#[expect(dead_code, reason = "each width suite uses only its headed or headless corpus helpers")]
mod fixed_width;

use fixed_width::{VALUE_LEN, value};

const MATERIALIZATION: &str = "materialization";

const ROWS: usize = 1_000;

#[derive(CsvDecode)]
struct Typed(u64, u64);

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn check_scan(total: usize, columns: usize) -> usize {
    assert_eq!(total, ROWS * columns, "scanner missed structural bytes");
    total
}

fn check_record(total: u64, columns: usize) -> u64 {
    let per_row = columns as u64 + (VALUE_LEN * 2) as u64;
    assert_eq!(total, ROWS as u64 * per_row, "wrong record shape");
    total
}

fn check_typed(total: u64) -> u64 {
    let expected = ROWS as u64 * (value(0) + value(1));
    assert_eq!(total, expected, "typed decode read the wrong fields");
    total
}

fn drop_it<T>(value: T) {
    drop(value);
}

macro_rules! width {
    ($module:ident, $columns:literal) => {
        mod $module {
            use std::hint::black_box;

            use coseva::ByteRecord;
            use coseva::benchmark::scan_selected;
            use coseva::format::Csv;
            use coseva::stream::adapters::SliceReader;

            use crate::fixed_width::{VALUE_LEN, headless_corpus, row, row_len};
            use crate::{ROWS, Typed, check_record, check_scan, check_typed, options};

            const COLUMNS: usize = $columns;
            const ROW_LEN: usize = row_len(COLUMNS);

            const ROW: [u8; ROW_LEN] = row::<COLUMNS, ROW_LEN>();

            static CORPUS: [u8; ROW_LEN * ROWS] = headless_corpus(&ROW);
            pub(super) static INPUT: &[u8] = &CORPUS;

            pub(super) fn borrowed_state() -> SliceReader<'static, Csv> {
                SliceReader::<Csv>::new(black_box(INPUT), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"))
            }

            pub(super) fn owned_state() -> (SliceReader<'static, Csv>, ByteRecord) {
                (borrowed_state(), ByteRecord::with_capacity(COLUMNS, COLUMNS * VALUE_LEN))
            }

            pub(super) fn scan() -> usize {
                black_box(check_scan(scan_selected(black_box(INPUT), b',', b'"', b'\n'), COLUMNS))
            }

            pub(super) fn borrowed(mut parser: SliceReader<'static, Csv>) -> (u64, SliceReader<'static, Csv>) {
                let mut total = 0_u64;
                while let Some(mut line) = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                {
                    let record = line
                        .record()
                        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                    total = total.wrapping_add(
                        record.len() as u64
                            + record.get(0).map_or(0, <[u8]>::len) as u64
                            + record.get(COLUMNS - 1).map_or(0, <[u8]>::len) as u64,
                    );
                }
                (black_box(check_record(total, COLUMNS)), parser)
            }

            pub(super) fn owned(state: (SliceReader<'static, Csv>, ByteRecord)) -> (u64, SliceReader<'static, Csv>, ByteRecord) {
                let (mut parser, mut record) = state;
                let mut total = 0_u64;
                while let Some(mut line) = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                {
                    line.read_byte_record_into(&mut record)
                        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                    total = total.wrapping_add(
                        record.len() as u64
                            + record.get(0).map_or(0, <[u8]>::len) as u64
                            + record.get(COLUMNS - 1).map_or(0, <[u8]>::len) as u64,
                    );
                }
                (black_box(check_record(total, COLUMNS)), parser, record)
            }

            pub(super) fn typed(mut parser: SliceReader<'static, Csv>) -> (u64, SliceReader<'static, Csv>) {
                let mut total = 0_u64;
                while let Some(mut line) = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                {
                    let row: Typed = line
                        .decoded()
                        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                    total = total.wrapping_add(row.0 + row.1);
                }
                (black_box(check_typed(total)), parser)
            }
        }
    };
}

width!(w6, 6);
width!(w20, 20);
width!(w60, 60);
width!(w128, 128);
width!(w200, 200);

// rustfmt repeatedly increases indentation in these nested benchmark attributes.
#[rustfmt::skip]
macro_rules! cases {
    (
        ($scan_identity:ident, $scan:ident, $scan_label:literal),
        ($borrowed_identity:ident, $borrowed:ident, $borrowed_label:literal),
        ($owned_identity:ident, $owned:ident, $owned_label:literal),
        ($typed_identity:ident, $typed:ident, $typed_label:literal),
        $module:ident,
        $scan_limit:literal,
        $borrowed_limit:literal,
        $typed_limit:literal
    ) => {
        #[apply(benchmark!)]
        #[metabench::benchmark(
            $scan_identity,
            MATERIALIZATION,
            $scan_label,
            gungraun_config = LibraryBenchmarkConfig::default().tool_override(
                Callgrind::default().hard_limits([(EventKind::Ir, $scan_limit)])
            )
        )]
        fn $scan() -> usize {
            $module::scan()
        }

        #[apply(benchmark!)]
        #[metabench::benchmark(
            $borrowed_identity,
            MATERIALIZATION,
            $borrowed_label,
            gungraun_config = LibraryBenchmarkConfig::default().tool_override(
                Callgrind::default().hard_limits([(EventKind::Ir, $borrowed_limit)])
            ),
            gungraun_setup = self::$module::borrowed_state,
            gungraun_teardown = drop_it
        )]
        fn $borrowed(parser: SliceReader<'static, Csv>) -> (u64, SliceReader<'static, Csv>) {
            $module::borrowed(parser)
        }

        #[apply(benchmark!)]
        #[metabench::benchmark(
            $owned_identity,
            MATERIALIZATION,
            $owned_label,
            gungraun_setup = self::$module::owned_state,
            gungraun_teardown = drop_it
        )]
        fn $owned(state: (SliceReader<'static, Csv>, ByteRecord)) -> (u64, SliceReader<'static, Csv>, ByteRecord) {
            $module::owned(state)
        }

        #[apply(benchmark!)]
        #[metabench::benchmark(
            $typed_identity,
            MATERIALIZATION,
            $typed_label,
            gungraun_config = LibraryBenchmarkConfig::default().tool_override(
                Callgrind::default().hard_limits([(EventKind::Ir, $typed_limit)])
            ),
            gungraun_setup = self::$module::borrowed_state,
            gungraun_teardown = drop_it
        )]
        fn $typed(parser: SliceReader<'static, Csv>) -> (u64, SliceReader<'static, Csv>) {
            $module::typed(parser)
        }
    };
}

// Hard limits are the measured Callgrind Ir baselines plus 2%.
cases!(
    (SCAN_6, scan_6, "scan_6"),
    (BORROWED_6, borrowed_6, "borrowed_6"),
    (OWNED_6, owned_6, "owned_6"),
    (TYPED_6, typed_6, "typed_6"),
    w6,
    57_726,
    316_260,
    505_978
);
cases!(
    (SCAN_20, scan_20, "scan_20"),
    (BORROWED_20, borrowed_20, "borrowed_20"),
    (OWNED_20, owned_20, "owned_20"),
    (TYPED_20, typed_20, "typed_20"),
    w20,
    191_601,
    483_523,
    673_241
);
cases!(
    (SCAN_60, scan_60, "scan_60"),
    (BORROWED_60, borrowed_60, "borrowed_60"),
    (OWNED_60, owned_60, "owned_60"),
    (TYPED_60, typed_60, "typed_60"),
    w60,
    574_101,
    1_022_081,
    1_211_799
);
cases!(
    (SCAN_128, scan_128, "scan_128"),
    (BORROWED_128, borrowed_128, "borrowed_128"),
    (OWNED_128, owned_128, "owned_128"),
    (TYPED_128, typed_128, "typed_128"),
    w128,
    1_224_351,
    1_895_406,
    2_085_124
);
cases!(
    (SCAN_200, scan_200, "scan_200"),
    (BORROWED_200, borrowed_200, "borrowed_200"),
    (OWNED_200, owned_200, "owned_200"),
    (TYPED_200, typed_200, "typed_200"),
    w200,
    1_912_851,
    2_854_264,
    3_043_982
);

fn span_vec_state(count: usize) -> Vec<Span> {
    (0..count)
        .filter_map(|index| {
            let start = index * 8;
            let source = if index % 4 == 0 { Source::Scratch } else { Source::Input };
            Span::new(source, start..start + 6, index % 4 == 0)
        })
        .collect()
}

#[apply(benchmark!)]
#[metabench::benchmark(SPAN_SET_FROM_VEC, MATERIALIZATION, "span_set_from_vec")]
#[bench::spans_64(args = (64_usize), setup = span_vec_state, teardown = drop_it)]
#[bench::spans_256(args = (256_usize), setup = span_vec_state, teardown = drop_it)]
#[bench::spans_1024(args = (1_024_usize), setup = span_vec_state, teardown = drop_it)]
fn span_set_from_vec(spans: Vec<Span>) -> SpanSet {
    let expected = spans.len();
    let set = SpanSet::from(black_box(spans));
    assert_eq!(set.len(), expected);
    black_box(set)
}

suite!(
    SCAN_6,
    BORROWED_6,
    OWNED_6,
    TYPED_6,
    SCAN_20,
    BORROWED_20,
    OWNED_20,
    TYPED_20,
    SCAN_60,
    BORROWED_60,
    OWNED_60,
    TYPED_60,
    SCAN_128,
    BORROWED_128,
    OWNED_128,
    TYPED_128,
    SCAN_200,
    BORROWED_200,
    OWNED_200,
    TYPED_200,
    SPAN_SET_FROM_VEC,
);
