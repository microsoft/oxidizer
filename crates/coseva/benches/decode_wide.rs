// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures decoding five named columns from a 100-column row, where most
//! fields are unused, next to `csv`.
//!
//! [`decode`](../decode/index.html) measures a six-column row naming two
//! columns; this suite measures a hundred-column row where the target names
//! five columns (`borrowed` and `owned`), plus a separate forty-column
//! permuted mapping group (`mapped`).
//!
//! # What is actually being compared
//!
//! The asymmetry is `decode`'s, unchanged: `csv` has no typed decoding of its
//! own, so its two cases go through Serde, whose derive ignores the ninety-five
//! columns the target does not name. Each crate takes its own shortest path
//! from bytes to a struct. It is not two implementations of one mechanism.
//!
//! # The corpus
//!
//! A hundred columns named `c00` through `c99`, each holding a distinct
//! five-digit number, so a record is exactly 600 bytes and every column is the
//! same width — a width distribution would otherwise be a second variable
//! moving alongside the column count. The target names `c03`, `c27`, `c51`,
//! `c76` and `c98`: five columns spread across the record so that no prefix of
//! it contains all of them and nothing can finish early.
//!
//! Fields are deliberately plain — unquoted, no escapes, ASCII digits. That
//! flatters both crates equally and keeps the measurement about column count
//! rather than about quote handling.
//!
//! # `borrowed` and `owned`
//!
//! `borrowed` decodes `c03` as a `&str` pointing into the record; `owned`
//! decodes it as a `String`, allocating once per record on both sides. The four
//! integers are the same in both, so the difference between the groups is one
//! allocation and nothing else.
//!
//! # `mapped`
//!
//! The `mapped` group selects forty of the hundred columns in reverse order
//! (the odd columns from 99 down to 21) and decodes them through
//! `Line::decoded`, which resolves the cached mapping on every record. It is
//! coseva only and is separate from the five-field `borrowed` and `owned`
//! groups above. `short_names` and `long_names` differ only in header-name
//! length: `unit_price_00`..`unit_price_99` versus
//! `customer_shipping_address_line_00`..`customer_shipping_address_line_99`,
//! over the same data rows.
//!
//! Setup decodes one representative row outside timing to verify that each
//! named field receives its intended column value; the timed loop checks the
//! aggregate sum across all rows.
//!
//! | Case          | 100     | 1000      | Per record |
//! |---------------|---------|-----------|------------|
//! | `short_names` | 635,012 | 5,952,212 |   5,908    |
//! | `long_names`  | 640,039 | 5,957,239 |   5,908    |
//!
//! The lookup confirms the cached mapping by comparing the addresses of the
//! name and alias slices, which a derived type passes unchanged on every
//! record. Comparing the bytes of every name instead costs 7,184 instructions
//! per record with short names and 7,104 with long ones, about 30 more per
//! name. The name length does not change the cost either way.
//!
//! In a separate paired run (Rust 1.97.1, x86-64-v3, bench profile),
//! borrowing the cached mapping after materialization instead of cloning
//! its `Arc` cut the marginal cost from 4962 to 4931 instructions for both
//! name lengths. The `full_line` plain identity control went from 19424
//! to 19385 instructions per row. Counts use the difference between the
//! two sizes in each group, divided by the difference in row counts.
//!
//! # Sparse projection with escaped fields
//!
//! `projection` holds the five selected columns fixed and gives each of the
//! other 95 columns 128 input bytes. The full-width control reads all fields
//! in header order but computes the same checksum. Only the sparse target
//! owns a five-byte string per row. Entries are microseconds per row for
//! one row / 100 rows (Criterion quick run on a shared host, not a gate).
//!
//! | Target | Plain | Quoted | Doubled quote |
//! |---|---:|---:|---:|
//! | Sparse iterator | 5.55 / 3.95 | 22.22 / 4.49 | 43.83 / 11.29 |
//! | Sparse line | 15.59 / 3.68 | 8.42 / 5.18 | 16.07 / 14.83 |
//! | Full iterator | 10.18 / 4.20 | 16.17 / 8.10 | 19.18 / 12.83 |
//! | Full line | 10.85 / 3.24 | 19.73 / 4.55 | 43.71 / 17.00 |
//!
//! Plain and quoted values borrow the input. Doubled quotes require
//! `95 * 125 = 11875` decoded scratch bytes per row. For both APIs, sparse
//! allocations were 15/114, 10/109 and 18/117 respectively. Full-width
//! counts were 14/14, 9/9 and 17/17. The extra eight allocations for escapes
//! occur on the first row; subsequent rows reuse that storage.
//!
//! A trial skipped omitted scratch writes in the general quoted parser.
//! The vectorized path still materialized those fields. For 100 escaped
//! rows the sparse iterator still allocated 43205 bytes in 117 allocations,
//! and Callgrind counted 6721900 instructions versus 6719700 without the
//! trial. Plain rows also cost more, so the extra checks were not retained.
//!
//! # Results
//!
//! Callgrind instruction counts. Per record is `(rows_1000 - rows_100) / 900`,
//! which cancels the fixed startup discussed below.
//!
//! `borrowed` — `c03: &str`, nothing allocated per record:
//!
//! | Case  | 1       | 10      | 100       | 1000       | Per record | vs `csv` |
//! |-------|---------|---------|-----------|------------|------------|----------|
//! | slice |  38,305 |  77,251 |   467,156 |  4,365,731 |   4,332    | -77%     |
//! | push  |  38,997 |  78,663 |   475,768 |  4,446,343 |   4,412    | -76%     |
//! | io    |  39,894 |  80,253 |   512,970 |  4,810,012 |   4,774    | -74%     |
//! | csv   |  18,713 | 184,295 | 1,846,254 | 18,466,626 |  18,467    |          |
//!
//! `owned` — `c03: String`, one allocation per record on both sides:
//!
//! | Case  | 1       | 10      | 100       | 1000       | Per record | vs `csv` |
//! |-------|---------|---------|-----------|------------|------------|----------|
//! | slice |  38,420 |  78,428 |   478,953 |  4,483,728 |   4,450    | -76%     |
//! | push  |  39,103 |  79,741 |   486,566 |  4,554,341 |   4,520    | -76%     |
//! | io    |  40,008 |  81,420 |   524,667 |  4,927,009 |   4,891    | -74%     |
//! | csv   |  18,820 | 185,365 | 1,856,954 | 18,573,626 |  18,574    |          |
//!
//! # The margin widens with width
//!
//! [`width_sweep`](../width_sweep/index.html) directly measures width scaling
//! for the borrowed plain-field workload over identical column contents across
//! 6, 20, 60, and 200 columns: 37.0 instructions per column for `slice`
//! against 170.8 for `csv`. Because the per-column slope differs more than the
//! fixed per-record cost, coseva's margin grows with record width.
//!
//! The separate `decode` (six columns, `slice` 62% under `csv`) and
//! `decode_wide` (one hundred columns, `slice` 77% under `csv`) tables reflect
//! that same direction across broader front ends, though they do not isolate
//! width on their own because their corpora differ in field content as well as
//! column count.
//!
//! Two secondary readings fall out of the tables and are worth stating because
//! they are consistency checks rather than claims. The `owned` group costs
//! about 115 instructions more per record than `borrowed` at this width, and
//! about 112 more in `decode` — one `String` allocation, unchanged by column
//! count, as it should be. And `io`'s premium over `slice` falls from 17% in
//! `decode` to 10% here: window bookkeeping is per record, not per column, so
//! it dilutes as records widen.
//!
//! Both of those read one file's table against another's, which `fixture.rs`
//! explains is not safe for absolute counts. They are stated as ratios within
//! each file for that reason, and offered as consistency checks rather than
//! measurements.
//!
//! # Why projection would not pay here
//!
//! Ninety-five of a hundred columns are discovered and never read, which is the
//! regime a projected kernel would be written for. The tables say it
//! would not pay: a discovered field costs one `Span` push, and the scan has
//! to cross its bytes either way to find where the next one begins. Skipping
//! the push saves the push. It does not save the crossing, and it costs the
//! vectorized scan that does the crossing quickly.
//!
//! This benchmark measures no projected kernel — it establishes only that
//! coseva's margin over `csv` grows rather
//! than shrinks in the regime where such a kernel would be expected to matter.
//!
//! # `rows_1` and the cost of a hundred headers
//!
//! `rows_1` is not a comparison and should not be read as one: `csv` parses its
//! header row in `setup`, outside the measured region, where coseva resolves
//! headers inside the first measured call. But coseva's column is worth
//! watching, because it is where a per-column setup cost shows up undiluted.
//!
//! The engine's header-name lookup, a hash table over all hundred header
//! names, is built on demand: the first time something resolves a name through
//! it, which is looking a column up or filtering by name, or typed decode of a
//! type wide enough to cross the indexing threshold, as `mapped` is. The
//! `borrowed` and `owned` targets name five columns, and five names against a
//! hundred headers stays under that threshold, so they resolve their columns
//! by scanning the header record and never build the lookup. The Serde path
//! never reads it either. Building it whenever the headers change instead adds
//! 13,089 instructions to `slice`'s `rows_1` in both groups, and 13,088 to
//! `push` and `io`. No per-record column differs by a single instruction
//! between the two, which is the point: it is all setup.
//!
//! What is left is real work — parsing the hundred-column header record and
//! keeping a copy of it, and `resolve_typed_mapping` scanning it once per named
//! column. That scan is `O(names x columns)`, and this corpus is close to its
//! worst case, since every header is exactly as long as every name and so no
//! length check can reject a candidate before the byte compare. It costs 22,393
//! instructions of `slice_borrowed`'s `rows_1`, half of them in `memcmp`.
//! Resolving the same five names by building the lookup and probing it once
//! per name costs 8,493 fewer, in every coseva case of both groups but `io`,
//! where it is 8,649 fewer, so at this width the threshold keeps these targets
//! on the more expensive of the two paths.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]
#![expect(
    clippy::cast_possible_truncation,
    reason = "the corpus builder's digits are one decimal place by construction"
)]

use std::hint::black_box;
use std::io::Cursor;
use std::sync::LazyLock;

use coseva::config::{Headers, ParseOptions};
use coseva::encoding::{CsvDecode, CsvDecodeOwned, DecodeRecord};
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const BORROWED: &str = "borrowed";
const OWNED: &str = "owned";
const MAPPED: &str = "mapped";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this file builds its own wide corpus and checksum")]
mod fixture;

use fixture::{BUFFER, drop_it};

/// The number of columns every record carries.
const COLUMNS: usize = 100;

/// The width of a column name, `c00` through `c99`.
const NAME_LEN: usize = 3;

/// The width of every field value, so a record is a fixed size and the corpus
/// can be built and differenced without measuring a length distribution.
const VALUE_LEN: usize = 5;

/// The width of the header row, one name and one delimiter per column.
const HEADER_LEN: usize = COLUMNS * (NAME_LEN + 1);

/// The width of a data row, one value and one delimiter per column.
const ROW_LEN: usize = COLUMNS * (VALUE_LEN + 1);

/// The value column `index` carries, chosen so every column holds a distinct
/// five-digit number and no selected column can be confused with another.
const fn value(index: usize) -> u64 {
    (10_000 + index * 137) as u64
}

/// The five columns the target names, spread across the width so that no
/// prefix of the record contains all of them.
const SELECTED: [usize; 5] = [3, 27, 51, 76, 98];

/// The checksum one record contributes: the length of the borrowed `c03` plus
/// the four parsed integers.
const PER_RECORD: u64 = VALUE_LEN as u64 + value(SELECTED[1]) + value(SELECTED[2]) + value(SELECTED[3]) + value(SELECTED[4]);

const fn header() -> [u8; HEADER_LEN] {
    let mut out = [0_u8; HEADER_LEN];
    let mut index = 0;
    while index < COLUMNS {
        let base = index * (NAME_LEN + 1);
        out[base] = b'c';
        out[base + 1] = b'0' + (index / 10) as u8;
        out[base + 2] = b'0' + (index % 10) as u8;
        out[base + 3] = if index + 1 == COLUMNS { b'\n' } else { b',' };
        index += 1;
    }
    out
}

const fn row() -> [u8; ROW_LEN] {
    let mut out = [0_u8; ROW_LEN];
    let mut index = 0;
    while index < COLUMNS {
        let base = index * (VALUE_LEN + 1);
        let mut remaining = value(index);
        let mut digit = VALUE_LEN;
        while digit > 0 {
            digit -= 1;
            out[base + digit] = b'0' + (remaining % 10) as u8;
            remaining /= 10;
        }
        out[base + VALUE_LEN] = if index + 1 == COLUMNS { b'\n' } else { b',' };
        index += 1;
    }
    out
}

static HEADER: [u8; HEADER_LEN] = header();
static ROW: [u8; ROW_LEN] = row();

/// A header row followed by `N` copies of [`ROW`], built at compile time so no
/// case pays to allocate its input.
const fn corpus<const N: usize>() -> [u8; N] {
    headed(&HEADER)
}

/// `header` followed by copies of [`ROW`] up to `N` bytes.
const fn headed<const N: usize>(header: &[u8]) -> [u8; N] {
    let mut out = [0_u8; N];
    let header_len = header.len();
    let mut index = 0;
    while index < header_len {
        out[index] = header[index];
        index += 1;
    }
    let mut offset = 0;
    while header_len + offset < N {
        out[header_len + offset] = ROW[offset % ROW_LEN];
        offset += 1;
    }
    out
}

static BUF_1: [u8; HEADER_LEN + ROW_LEN] = corpus();
static BUF_10: [u8; HEADER_LEN + ROW_LEN * 10] = corpus();
static BUF_100: [u8; HEADER_LEN + ROW_LEN * 100] = corpus();
static BUF_1000: [u8; HEADER_LEN + ROW_LEN * 1000] = corpus();

static ROWS_1: &[u8] = &BUF_1;
static ROWS_10: &[u8] = &BUF_10;
static ROWS_100: &[u8] = &BUF_100;
static ROWS_1000: &[u8] = &BUF_1000;

/// The two name prefixes of the `mapped` group's headers, each followed by the
/// column's two digits: a short and a long multi-word column name.
const SHORT_PREFIX: &[u8] = b"unit_price_";
const LONG_PREFIX: &[u8] = b"customer_shipping_address_line_";

const SHORT_HEADER_LEN: usize = COLUMNS * (SHORT_PREFIX.len() + 3);
const LONG_HEADER_LEN: usize = COLUMNS * (LONG_PREFIX.len() + 3);

/// A header naming every column `prefix` followed by its two digits.
const fn named_header<const H: usize>(prefix: &[u8]) -> [u8; H] {
    let mut out = [0_u8; H];
    let width = prefix.len() + 3;
    let mut index = 0;
    while index < COLUMNS {
        let base = index * width;
        let mut byte = 0;
        while byte < prefix.len() {
            out[base + byte] = prefix[byte];
            byte += 1;
        }
        out[base + prefix.len()] = b'0' + (index / 10) as u8;
        out[base + prefix.len() + 1] = b'0' + (index % 10) as u8;
        out[base + width - 1] = if index + 1 == COLUMNS { b'\n' } else { b',' };
        index += 1;
    }
    out
}

static SHORT_HEADER: [u8; SHORT_HEADER_LEN] = named_header(SHORT_PREFIX);
static LONG_HEADER: [u8; LONG_HEADER_LEN] = named_header(LONG_PREFIX);

static SHORT_100: [u8; SHORT_HEADER_LEN + ROW_LEN * 100] = headed(&SHORT_HEADER);
static SHORT_1000: [u8; SHORT_HEADER_LEN + ROW_LEN * 1000] = headed(&SHORT_HEADER);
static LONG_100: [u8; LONG_HEADER_LEN + ROW_LEN * 100] = headed(&LONG_HEADER);
static LONG_1000: [u8; LONG_HEADER_LEN + ROW_LEN * 1000] = headed(&LONG_HEADER);

/// The struct that borrows `c03` from the record, so no case in the `borrowed`
/// group allocates per record.
#[derive(CsvDecode)]
struct WideRef<'input> {
    c03: &'input str,
    c27: u64,
    c51: u64,
    c76: u64,
    c98: u64,
}

/// The struct that owns `c03`, so every case in the `owned` group allocates a
/// `String` per record on both sides.
#[derive(CsvDecode)]
struct WideOwned {
    c03: String,
    c27: u64,
    c51: u64,
    c76: u64,
    c98: u64,
}

/// The `csv` crate has no typed decoding, so its two cases go through Serde.
/// Serde's derive ignores the ninety-five columns these do not name.
#[derive(serde::Deserialize)]
struct CsvWideRef<'input> {
    c03: &'input str,
    c27: u64,
    c51: u64,
    c76: u64,
    c98: u64,
}

#[derive(serde::Deserialize)]
struct CsvWideOwned {
    c03: String,
    c27: u64,
    c51: u64,
    c76: u64,
    c98: u64,
}

/// Declare a `mapped` target: forty of the hundred columns, the odd ones from
/// 99 down to 21, so the mapping is a permutation of a subset of the header.
macro_rules! mapped_target {
    ($name:ident: $($field:ident),+ $(,)?) => {
        #[derive(CsvDecode)]
        #[expect(
            clippy::struct_field_names,
            reason = "the shared prefix is the realistic column name being measured"
        )]
        struct $name {
            $($field: u64,)+
        }

        impl $name {
            fn total(&self) -> u64 {
                0 $(+ self.$field)+
            }

            fn verify_fields(&self) {
                let mut column = 99_usize;
                $(
                    assert_eq!(
                        self.$field,
                        value(column),
                        "mapped decode assigned the wrong column to {}",
                        stringify!($field),
                    );
                    column -= 2;
                )+
                assert_eq!(column, 19, "mapped target must cover odd columns 99 down to 21");
            }
        }
    };
}

mapped_target!(
    ShortNames: unit_price_99, unit_price_97, unit_price_95, unit_price_93, unit_price_91,
    unit_price_89, unit_price_87, unit_price_85, unit_price_83, unit_price_81, unit_price_79,
    unit_price_77, unit_price_75, unit_price_73, unit_price_71, unit_price_69, unit_price_67,
    unit_price_65, unit_price_63, unit_price_61, unit_price_59, unit_price_57, unit_price_55,
    unit_price_53, unit_price_51, unit_price_49, unit_price_47, unit_price_45, unit_price_43,
    unit_price_41, unit_price_39, unit_price_37, unit_price_35, unit_price_33, unit_price_31,
    unit_price_29, unit_price_27, unit_price_25, unit_price_23, unit_price_21,
);

mapped_target!(
    LongNames: customer_shipping_address_line_99, customer_shipping_address_line_97,
    customer_shipping_address_line_95, customer_shipping_address_line_93,
    customer_shipping_address_line_91, customer_shipping_address_line_89,
    customer_shipping_address_line_87, customer_shipping_address_line_85,
    customer_shipping_address_line_83, customer_shipping_address_line_81,
    customer_shipping_address_line_79, customer_shipping_address_line_77,
    customer_shipping_address_line_75, customer_shipping_address_line_73,
    customer_shipping_address_line_71, customer_shipping_address_line_69,
    customer_shipping_address_line_67, customer_shipping_address_line_65,
    customer_shipping_address_line_63, customer_shipping_address_line_61,
    customer_shipping_address_line_59, customer_shipping_address_line_57,
    customer_shipping_address_line_55, customer_shipping_address_line_53,
    customer_shipping_address_line_51, customer_shipping_address_line_49,
    customer_shipping_address_line_47, customer_shipping_address_line_45,
    customer_shipping_address_line_43, customer_shipping_address_line_41,
    customer_shipping_address_line_39, customer_shipping_address_line_37,
    customer_shipping_address_line_35, customer_shipping_address_line_33,
    customer_shipping_address_line_31, customer_shipping_address_line_29,
    customer_shipping_address_line_27, customer_shipping_address_line_25,
    customer_shipping_address_line_23, customer_shipping_address_line_21,
);

/// The checksum one `mapped` record contributes: the sum of the forty named
/// columns.
const MAPPED_PER_RECORD: u64 = {
    let mut total = 0;
    let mut column = 21;
    while column < COLUMNS {
        total += value(column);
        column += 2;
    }
    total
};

/// The number of data rows in `input`, excluding its header.
fn rows_in(input: &[u8]) -> u64 {
    ((input.len() - HEADER_LEN) / ROW_LEN) as u64
}

/// Assert the case decoded the intended five columns of every record.
///
/// Asserted rather than assumed, so a case that silently read the wrong column
/// — or a mapping that resolved to the wrong offsets — cannot still look
/// comparable. Both groups produce this same checksum.
fn check(total: u64, rows: u64) -> u64 {
    let expected = rows * PER_RECORD;
    assert_eq!(total, expected, "benchmark decoded the wrong fields");
    total
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(BUFFER)
}

type SliceState = (SliceReader<'static, Csv>, &'static [u8]);
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, &'static [u8]);
type PushState = (ByteReader<Csv>, &'static [u8]);
type CsvState = (
    ::csv::Reader<Cursor<&'static [u8]>>,
    ::csv::ByteRecord,
    ::csv::ByteRecord,
    &'static [u8],
);

fn slice_state(input: &'static [u8]) -> SliceState {
    let parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

fn io_state(input: &'static [u8]) -> IoState {
    let parser = IoReader::<_, Csv>::new(Cursor::new(input), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

fn push_state(input: &'static [u8]) -> PushState {
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

// The generated benchmark module below takes the `csv` name, so the crate
// itself is reached through an absolute path everywhere in this file.
//
// The headers are cloned in setup because reading them inside the measured loop
// would both borrow-conflict with `&mut reader` and measure the wrong thing.
fn csv_state(input: &'static [u8]) -> CsvState {
    let mut reader = ::csv::ReaderBuilder::new()
        .has_headers(true)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(input));
    let headers = reader
        .byte_headers()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .clone();
    (reader, ::csv::ByteRecord::with_capacity(ROW_LEN, COLUMNS), headers, input)
}

/// The checksum contribution of one decoded row, written once so the eight
/// cases cannot drift apart in what they charge themselves for.
fn fold_ref(row: &WideRef<'_>) -> u64 {
    row.c03.len() as u64 + row.c27 + row.c51 + row.c76 + row.c98
}

fn fold_owned(row: &WideOwned) -> u64 {
    row.c03.len() as u64 + row.c27 + row.c51 + row.c76 + row.c98
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE_BORROWED, BORROWED, "slice_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = slice_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = slice_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice_borrowed(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let row: WideRef = line.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(fold_ref(&row));
    }
    (black_box(check(total, rows_in(input))), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_BORROWED, BORROWED, "io_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = io_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = io_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = io_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = io_state, teardown = drop_it)]
fn io_borrowed(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let row: WideRef = line.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(fold_ref(&row));
    }
    (black_box(check(total, rows_in(input))), parser)
}

// `finish` stays inside the measured region because it signals EOF once per
// stream, even for these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH_BORROWED, BORROWED, "push_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = push_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = push_state, teardown = drop_it)]
fn push_borrowed(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    {
        let mut items = parser.push(input).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain_borrowed(&mut items));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain_borrowed(&mut tail));
    (black_box(check(total, rows_in(input))), tail)
}

fn drain_borrowed<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let row: WideRef = line.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(fold_ref(&row));
    }
    total
}

// The `csv` crate deserializing from its own `ByteRecord`, since it has neither
// a typed decoding path nor a borrowed record form.
#[apply(benchmark!)]
#[metabench::benchmark(CSV_BORROWED, BORROWED, "csv_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = csv_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = csv_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = csv_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = csv_state, teardown = drop_it)]
fn csv_borrowed(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, ::csv::ByteRecord) {
    let (mut reader, mut record, headers, input) = state;
    let mut total = 0_u64;
    while reader
        .read_byte_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let row: CsvWideRef = record
            .deserialize(Some(&headers))
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(row.c03.len() as u64 + row.c27 + row.c51 + row.c76 + row.c98);
    }
    (black_box(check(total, rows_in(input))), reader, record, headers)
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE_OWNED, OWNED, "slice_owned")]
#[bench::rows_1(args = (ROWS_1), setup = slice_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = slice_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice_owned(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let row: WideOwned = line.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(fold_owned(&row));
    }
    (black_box(check(total, rows_in(input))), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_OWNED, OWNED, "io_owned")]
#[bench::rows_1(args = (ROWS_1), setup = io_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = io_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = io_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = io_state, teardown = drop_it)]
fn io_owned(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let row: WideOwned = line.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(fold_owned(&row));
    }
    (black_box(check(total, rows_in(input))), parser)
}

// `finish` stays inside the measured region because it signals EOF once per
// stream, even for these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH_OWNED, OWNED, "push_owned")]
#[bench::rows_1(args = (ROWS_1), setup = push_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = push_state, teardown = drop_it)]
fn push_owned(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    {
        let mut items = parser.push(input).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain_owned(&mut items));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain_owned(&mut tail));
    (black_box(check(total, rows_in(input))), tail)
}

fn drain_owned<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let row: WideOwned = line.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(fold_owned(&row));
    }
    total
}

// The `csv` crate deserializing an owned struct from its own `ByteRecord`.
#[apply(benchmark!)]
#[metabench::benchmark(CSV_OWNED, OWNED, "csv_owned")]
#[bench::rows_1(args = (ROWS_1), setup = csv_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = csv_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = csv_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = csv_state, teardown = drop_it)]
fn csv_owned(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, ::csv::ByteRecord) {
    let (mut reader, mut record, headers, input) = state;
    let mut total = 0_u64;
    while reader
        .read_byte_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let row: CsvWideOwned = record
            .deserialize(Some(&headers))
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(row.c03.len() as u64 + row.c27 + row.c51 + row.c76 + row.c98);
    }
    (black_box(check(total, rows_in(input))), reader, record, headers)
}

type MappedState = (SliceReader<'static, Csv>, u64);

fn verify_mapped_row<T: CsvDecodeOwned>(input: &'static [u8], verify: fn(&T)) {
    let mut parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut first = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .expect("mapped fixture must contain at least one row");
    let row: T = first.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    verify(&row);
}

fn short_state(input: &'static [u8]) -> MappedState {
    verify_mapped_row::<ShortNames>(input, ShortNames::verify_fields);
    let (parser, _) = slice_state(input);
    (parser, ((input.len() - SHORT_HEADER_LEN) / ROW_LEN) as u64)
}

fn long_state(input: &'static [u8]) -> MappedState {
    verify_mapped_row::<LongNames>(input, LongNames::verify_fields);
    let (parser, _) = slice_state(input);
    (parser, ((input.len() - LONG_HEADER_LEN) / ROW_LEN) as u64)
}

/// Decode every record through `Line::decoded` and assert the timed aggregate
/// sum across all rows.
///
/// Exact per-field column assignment is verified outside timing during setup.
fn decode_mapped<T: CsvDecodeOwned>(state: MappedState, total_of: fn(&T) -> u64) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, rows) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let row: T = line.decoded().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(total_of(&row));
    }
    assert_eq!(total, rows * MAPPED_PER_RECORD, "mapped decode aggregate total mismatched");
    (black_box(total), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(SHORT_NAMES, MAPPED, "short_names")]
#[bench::rows_100(args = (SHORT_100.as_slice()), setup = short_state, teardown = drop_it)]
#[bench::rows_1000(args = (SHORT_1000.as_slice()), setup = short_state, teardown = drop_it)]
fn short_names(state: MappedState) -> (u64, SliceReader<'static, Csv>) {
    decode_mapped(state, ShortNames::total)
}

#[apply(benchmark!)]
#[metabench::benchmark(LONG_NAMES, MAPPED, "long_names")]
#[bench::rows_100(args = (LONG_100.as_slice()), setup = long_state, teardown = drop_it)]
#[bench::rows_1000(args = (LONG_1000.as_slice()), setup = long_state, teardown = drop_it)]
fn long_names(state: MappedState) -> (u64, SliceReader<'static, Csv>) {
    decode_mapped(state, LongNames::total)
}

const PROJECTION: &str = "decode_wide/projection";
const OMITTED_WIDTH: usize = 128;
const PROJECTION_ROW: usize = SELECTED.len() * (VALUE_LEN + 1) + (COLUMNS - SELECTED.len()) * (OMITTED_WIDTH + 1);

fn projection_input(quoted: bool, escaped: bool) -> Vec<u8> {
    let mut row = Vec::with_capacity(PROJECTION_ROW);
    for index in 0..COLUMNS {
        if SELECTED.contains(&index) {
            row.extend_from_slice(value(index).to_string().as_bytes());
        } else {
            let start = row.len();
            row.resize(start + OMITTED_WIDTH, b'x');
            if quoted {
                row[start] = b'"';
                row[start + OMITTED_WIDTH - 1] = b'"';
            }
            if escaped {
                row[start + 64..start + 66].copy_from_slice(b"\"\"");
            }
        }
        row.push(if index + 1 == COLUMNS { b'\n' } else { b',' });
    }
    assert_eq!(row.len(), PROJECTION_ROW);
    let mut input = HEADER.to_vec();
    input.extend(row.repeat(100));
    input
}

static PLAIN: LazyLock<Vec<u8>> = LazyLock::new(|| projection_input(false, false));
static QUOTED: LazyLock<Vec<u8>> = LazyLock::new(|| projection_input(true, false));
static ESCAPED: LazyLock<Vec<u8>> = LazyLock::new(|| projection_input(true, true));

struct FullWidth(u64);

impl<'row> CsvDecode<'row> for FullWidth {
    fn field_names() -> &'static [&'static str] {
        static NAMES: LazyLock<Vec<&str>> = LazyLock::new(|| {
            HEADER
                .chunks_exact(NAME_LEN + 1)
                .map(|name| str::from_utf8(&name[..NAME_LEN]).expect("generated ASCII header"))
                .collect()
        });
        &NAMES
    }

    fn csv_decode<R: DecodeRecord<'row> + ?Sized>(record: &R) -> Result<Self, coseva::Error> {
        let fields: [&[u8]; COLUMNS] = std::array::from_fn(|index| record.get_field(index).expect("every generated row has 100 columns"));
        black_box(&fields);
        let [first, rest @ ..] = SELECTED;
        Ok(Self(
            fields[first].len() as u64
                + rest
                    .iter()
                    .map(|&i| {
                        str::from_utf8(fields[i])
                            .expect("ASCII digits")
                            .parse::<u64>()
                            .expect("five-digit integer")
                    })
                    .sum::<u64>(),
        ))
    }
}

fn projection_state(input: &'static [u8], rows: usize) -> MappedState {
    let input = &input[..HEADER_LEN + rows * PROJECTION_ROW];
    (slice_state(input).0, rows as u64)
}

fn verify_projection((total, (_, rows)): (u64, MappedState)) {
    assert_eq!(total, rows * PER_RECORD);
}

macro_rules! projection {
    ($id:ident, $function:ident, $name:literal, $target:ty, $fold:expr, $iterator:literal) => {
        #[apply(benchmark_large!)]
        #[metabench::benchmark($id, PROJECTION, $name)]
        #[bench::plain_1(args = (&PLAIN, 1), setup = projection_state, teardown = verify_projection)]
        #[bench::quoted_1(args = (&QUOTED, 1), setup = projection_state, teardown = verify_projection)]
        #[bench::escaped_1(args = (&ESCAPED, 1), setup = projection_state, teardown = verify_projection)]
        #[bench::plain_100(args = (&PLAIN, 100), setup = projection_state, teardown = verify_projection)]
        #[bench::quoted_100(args = (&QUOTED, 100), setup = projection_state, teardown = verify_projection)]
        #[bench::escaped_100(args = (&ESCAPED, 100), setup = projection_state, teardown = verify_projection)]
        fn $function(mut state: MappedState) -> (u64, MappedState) {
            let mut total = 0;
            if $iterator {
                for row in state.0.decoded_records::<$target>() {
                    total += ($fold)(&row.expect("valid projection corpus"));
                }
            } else {
                while let Some(mut line) = state.0.next_line().expect("valid projection corpus") {
                    total += ($fold)(&line.decoded::<$target>().expect("all selected columns are present"));
                }
            }
            (black_box(total), state)
        }
    };
}

projection!(SPARSE_ITER, sparse_iter, "sparse_iter", WideOwned, fold_owned, true);
projection!(SPARSE_LINE, sparse_line, "sparse_line", WideOwned, fold_owned, false);
projection!(FULL_ITER, full_iter, "full_iter", FullWidth, |row: &FullWidth| row.0, true);
projection!(FULL_LINE, full_line, "full_line", FullWidth, |row: &FullWidth| row.0, false);

suite!(
    SLICE_BORROWED,
    IO_BORROWED,
    PUSH_BORROWED,
    CSV_BORROWED,
    SLICE_OWNED,
    IO_OWNED,
    PUSH_OWNED,
    CSV_OWNED,
    SHORT_NAMES,
    LONG_NAMES,
    SPARSE_ITER,
    SPARSE_LINE,
    FULL_ITER,
    FULL_LINE,
);
