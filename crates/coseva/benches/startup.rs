// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What a parser costs before it has produced anything, as the header widens.
//!
//! Every other suite here measures per-record work, and reports a `rows_1`
//! column that mixes it with everything a parser does once. That column is not
//! a comparison — front ends resolve headers at different moments, and the
//! `csv` crate parses its header row in `setup`, outside the measured region —
//! so the fixed cost has to be inferred from a number built to measure
//! something else.
//!
//! It is worth measuring directly because startup work is invisible to every
//! per-record column: building the header-name lookup over all hundred header
//! names of [`decode_wide`](../decode_wide/index.html) when nothing goes on to
//! read it costs 13,089 instructions and moves no per-record number at all. A
//! suite that watches startup on its own axis catches that class of thing on
//! its own terms.
//!
//! # The axis
//!
//! Header count: 6, 20, 60 and 200 columns. Column `i` is named `cNNN`, always
//! four characters, and holds `10000 + i * 137`, always five digits — the same
//! corpus construction [`width_sweep`](../width_sweep/index.html) uses, so a
//! column holds identical bytes at every width and only the count varies.
//!
//! The corpus is a header row and two data rows. Nothing here reads past the
//! first record, and the second row exists only so that reading one record is
//! not also reaching end of input.
//!
//! # The four cases
//!
//! `construct` builds the parser and stops. `headless` builds it over the same
//! bytes with [`Headers::None`] and reads one record, so the header row is
//! parsed as data and no header work happens at all. `first` builds it and
//! reads one record with the header row consumed as a header. `lookup` builds
//! it and resolves one column by name — the last one, so a scan cannot finish
//! early.
//!
//! Reading them against each other is the point. `first` minus `construct` is
//! what the first record costs including whatever header work it triggers,
//! `first` minus `headless` isolates the header work from the record work that
//! the same bytes cost either way, and `lookup` minus `construct` is what
//! resolving a name costs, which is where a structure built over every header
//! name would appear.
//!
//! A fifth case builds two parsers instead of one, at a single width. It
//! exists only to separate a per-parser construction cost from a one-time
//! initialization that the first parser in a process would pay, which a single
//! measurement cannot distinguish and which turns out to matter here.
//!
//! # Results
//!
//! Callgrind instruction counts. Each case is measured whole, so `first` and
//! `lookup` include the construction that `construct` measures on its own.
//!
//! | Headers | `construct` | `headless` | `first` | `lookup` | `csv` construct | `csv` first |
//! |---------|-------------|------------|---------|----------|-----------------|-------------|
//! |       6 |         845 |      1,781 |   2,722 |    3,687 |         257,396 |     262,755 |
//! |      20 |         845 |      2,203 |   4,214 |    5,646 |         257,396 |     268,969 |
//! |      60 |         845 |      2,679 |   7,412 |   11,425 |         257,396 |     279,489 |
//! |     200 |         845 |      4,629 |  18,826 |   37,700 |         257,396 |     312,241 |
//!
//! # Construction is free here and expensive there
//!
//! `construct` is 845 instructions at every width, because building a
//! `SliceParser` does not look at the header: header resolution is deferred to
//! whatever first needs it. The number is identical at 6 and at 200 columns,
//! which is the clearest possible statement that nothing header-shaped happens
//! in the constructor.
//!
//! The `csv` crate's reader costs 257,396 instructions to construct, also at
//! every width. That is not header work either — it is the same at 6 columns
//! as at 200, and `csv` has not read the header at that point. It is the
//! state machine `csv-core` builds up front.
//!
//! A single measurement could not tell a per-reader cost from a one-time
//! initialization that the first reader in a process happens to pay, and
//! 257,396 is large enough that the distinction matters. So both are measured
//! twice in one benchmark: two `SliceParser`s cost 1,866 against 845 for one,
//! and the 176 beyond twice 845 is the benchmark moving both parsers into the
//! pair it returns; two `csv` readers cost 514,771 against 257,396 for one. The
//! second reader costs 257,375 — the same as the first. It is a per-reader
//! cost, and a caller that opens many documents pays it on every one of them.
//!
//! Reaching the first record therefore costs 16.6 times less through coseva at
//! 200 columns and 97 times less at 6.
//!
//! # What header setup costs
//!
//! Subtracting `construct` from `first` leaves what the header and the first
//! record cost together:
//!
//! | Headers | coseva | `csv`  |
//! |---------|--------|--------|
//! |       6 |  1,877 |  5,359 |
//! |      20 |  3,369 | 11,573 |
//! |      60 |  6,567 | 22,093 |
//! |     200 | 17,981 | 54,845 |
//!
//! coseva is ahead at every width, and grows at about 83 instructions per
//! column against `csv`'s 255.
//!
//! The `headless` case separates the two halves of that growth. Without it
//! the suite cannot say which part is the header and which is the first
//! record, because every other case reads
//! a record with a header. `headless` parses
//! the identical bytes with [`Headers::None`], so `first` minus `headless` is
//! the header work alone and `headless` minus `construct` is the record work
//! that is paid either way:
//!
//! | Headers | record only | header only |
//! |---------|-------------|-------------|
//! |       6 |         936 |         941 |
//! |      20 |       1,358 |       2,011 |
//! |      60 |       1,834 |       4,733 |
//! |     200 |       3,784 |      14,197 |
//!
//! Reading a record grows at about 15 instructions per column, and header
//! setup at about 68, for bytes of the same shape. The gap is copying the
//! header row: the engine keeps it as a `ByteRecord` of its own, appended one
//! field at a time. At 200 columns that is 3,000 instructions in 200 calls to
//! `memcpy` and about 8,200 more in `ensure_headers`, where the per-field
//! append is inlined, against about 2,600 for parsing the header row itself.
//!
//! `StructCache` is not in these numbers. It validates every header name as
//! UTF-8 and copies each one to the heap, 200 allocations for a 200-column
//! file, and only the Serde path reads it. Syncing it from
//! `on_headers_changed` for every parser that sets a header — including the
//! great majority that never deserialize anything — makes header setup grow at
//! about 389 instructions per column instead of 68, with 43% of `first_200` in
//! glibc's `malloc` and 15% in `core::str::converts::from_utf8`. Those figures
//! are with the `serde` feature on, which as built adds 117 instructions to
//! `construct` and leaves header setup at 68 per column.
//!
//! So it is deferred to the first Serde call, under the constraint that the
//! deferral cost the Serde path nothing. Two ways of arranging it do not meet
//! that constraint. Testing a readiness flag
//! inside the per-record deserialize entry point costs 1.5% to 2.4% on every
//! Serde benchmark; holding the names in one arena allocation instead of one
//! per column halves the setup win and costs 4% per record, because resolving a
//! name goes from indexing a `Vec` to two bounds-checked offset lookups. What
//! works is folding the readiness test into the header check the Serde path
//! already runs per record, so the second and every later record reaches
//! neither — which makes the Serde suites 1.7% to 3.4% *faster* at 1,000 rows
//! rather than slower.
//!
//! # Resolving a name by string costs more than the record does
//!
//! `lookup` minus `construct` is the header plus one `header_index` call:
//! 2,842 at 6 columns and 36,855 at 200. Subtracting `first`, which does the
//! same header work and reads a record instead, sets the two against each
//! other: resolving the name costs 965 more than the record at 6 columns,
//! rising to 18,874 more at 200, about 92 instructions per column.
//!
//! That is the header-name lookup being built. A caller that decodes by Serde,
//! or decodes a type narrow enough that its columns are found by scanning the
//! header record, never resolves a name this way and never pays it; looking a
//! column up or filtering by name does, and so does typed decode of a type wide
//! enough to cross the indexing threshold. The shape of this row is the reason
//! the lookup is built on demand, and this suite is where a change that built
//! it eagerly would show up immediately rather than as an unexplained shift in
//! somebody else's `rows_1`. Built from `on_headers_changed` instead, it moves
//! `first` from 2,722 to 3,809 instructions at 6 columns and from 18,826 to
//! 40,129 at 200, while `construct` and `headless` do not move at all.
//!
//! The lookup copies no name: it holds column numbers and reads a name back
//! from the header record the engine already owns when it has to compare one.
//! Its table is kept at most half full, with a power-of-two number of slots at
//! least twice the column count, and every build first fills it with vacant
//! slots. At 200 columns that is 512 sixteen-byte slots, which Callgrind counts
//! as 8,195 instructions of `memset`, about one per byte, against 127 for the
//! 128 slots at 60 columns. That is why the per-column cost is not flat:
//! `lookup` minus `first` grows by 33 instructions per column from 6 to 20
//! columns, 64.5 from 20 to 60 and 106 from 60 to 200, and the fill alone
//! accounts for 58 of those 106.
//!
//! # What this does not measure
//!
//! Steady-state parsing, which every other suite covers. These numbers are
//! paid once per parser, so they matter to a caller that opens many small
//! documents and are close to irrelevant to one that opens a large one — a
//! distinction the per-record suites cannot make and this one cannot make for
//! them.
//!
//! `io` and `push` are left out. Their construction additionally allocates a
//! read buffer whose size is a configured constant rather than a function of
//! the header, so they would add a flat offset to every row without changing
//! how the rows relate to each other.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]
#![expect(
    clippy::cast_possible_truncation,
    reason = "the corpus builder's digits are one decimal place by construction"
)]

use std::hint::black_box;
use std::io::Cursor;

use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const STARTUP: &str = "startup";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this file builds its own header-swept corpus")]
mod fixture;

use fixture::drop_it;

/// The width of a column name, `cNNN`, fixed so a name costs the same at every
/// width in the sweep.
const NAME_LEN: usize = 4;

/// The width of every field value, so the data rows are a fixed size and only
/// the header count varies.
const VALUE_LEN: usize = 5;

/// The value column `index` carries, at every width.
const fn value(index: usize) -> u64 {
    (10_000 + index * 137) as u64
}

/// Build one width's corpus and its three measured cases.
macro_rules! width {
    ($module:ident, $columns:literal, $last:literal) => {
        mod $module {
            use super::*;

            const COLUMNS: usize = $columns;
            const HEADER_LEN: usize = COLUMNS * (NAME_LEN + 1);
            const ROW_LEN: usize = COLUMNS * (VALUE_LEN + 1);

            const fn header() -> [u8; HEADER_LEN] {
                let mut out = [0_u8; HEADER_LEN];
                let mut index = 0;
                while index < COLUMNS {
                    let base = index * (NAME_LEN + 1);
                    out[base] = b'c';
                    out[base + 1] = b'0' + (index / 100) as u8;
                    out[base + 2] = b'0' + ((index / 10) % 10) as u8;
                    out[base + 3] = b'0' + (index % 10) as u8;
                    out[base + 4] = if index + 1 == COLUMNS { b'\n' } else { b',' };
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

            /// A header row and two data rows, built at compile time so no case
            /// pays to allocate its input.
            const fn corpus<const N: usize>() -> [u8; N] {
                let mut out = [0_u8; N];
                let mut index = 0;
                while index < HEADER_LEN {
                    out[index] = HEADER[index];
                    index += 1;
                }
                let mut offset = 0;
                while HEADER_LEN + offset < N {
                    out[HEADER_LEN + offset] = ROW[offset % ROW_LEN];
                    offset += 1;
                }
                out
            }

            static BUF: [u8; HEADER_LEN + ROW_LEN * 2] = corpus();

            pub(super) static INPUT: &[u8] = &BUF;

            /// The name of the last column, resolved by `lookup` so that a scan
            /// over the header cannot finish early.
            pub(super) const LAST: &str = $last;

            /// The number of fields every record carries, asserted so a case
            /// cannot quietly parse something else and still look comparable.
            pub(super) const FIELDS: usize = COLUMNS;
        }
    };
}

width!(w6, 6, "c005");
width!(w20, 20, "c019");
width!(w60, 60, "c059");
width!(w200, 200, "c199");

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord)
}

/// The same configuration with the header policy removed, so the header row is
/// read as data and no header work happens at all.
fn headless_options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

type CsvReader = ::csv::Reader<Cursor<&'static [u8]>>;

fn input(input: &'static [u8]) -> &'static [u8] {
    input
}

/// Build a parser over `input` and return it without reading anything.
fn build(input: &'static [u8]) -> SliceReader<'static, Csv> {
    SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"))
}

/// Build a parser that treats the header row as data.
fn build_headless(input: &'static [u8]) -> SliceReader<'static, Csv> {
    SliceReader::<Csv>::new(input, headless_options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"))
}

/// Build a `csv` reader over `input`, which does not touch the header either
/// until something asks for it.
fn build_csv(input: &'static [u8]) -> CsvReader {
    ::csv::ReaderBuilder::new().has_headers(true).from_reader(Cursor::new(input))
}

/// Generate the six measured cases for one width.
macro_rules! cases {
    (
        ($construct_identity:ident, $construct:ident, $construct_label:literal),
        ($headless_identity:ident, $headless:ident, $headless_label:literal),
        ($first_identity:ident, $first:ident, $first_label:literal),
        ($lookup_identity:ident, $lookup:ident, $lookup_label:literal),
        ($csv_construct_identity:ident, $csv_construct:ident, $csv_construct_label:literal),
        ($csv_first_identity:ident, $csv_first:ident, $csv_first_label:literal),
        $module:ident
    ) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($headless_identity, STARTUP, $headless_label)]
        #[bench::w(args = ($module::INPUT), setup = input, teardown = drop_it)]
        fn $headless(input: &'static [u8]) -> (usize, SliceReader<'static, Csv>) {
            let mut parser = build_headless(input);
            let fields = {
                let mut line = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                    .expect("the corpus holds three records");
                line.record()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                    .len()
            };
            assert_eq!(fields, $module::FIELDS, "benchmark read the wrong record");
            (black_box(fields), parser)
        }

        #[apply(benchmark!)]
        #[metabench::benchmark($construct_identity, STARTUP, $construct_label)]
        #[bench::w(args = ($module::INPUT), setup = input, teardown = drop_it)]
        fn $construct(input: &'static [u8]) -> SliceReader<'static, Csv> {
            black_box(build(input))
        }

        #[apply(benchmark!)]
        #[metabench::benchmark($first_identity, STARTUP, $first_label)]
        #[bench::w(args = ($module::INPUT), setup = input, teardown = drop_it)]
        fn $first(input: &'static [u8]) -> (usize, SliceReader<'static, Csv>) {
            let mut parser = build(input);
            let fields = {
                let mut line = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                    .expect("the corpus holds two records");
                line.record()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                    .len()
            };
            assert_eq!(fields, $module::FIELDS, "benchmark read the wrong record");
            (black_box(fields), parser)
        }

        #[apply(benchmark!)]
        #[metabench::benchmark($lookup_identity, STARTUP, $lookup_label)]
        #[bench::w(args = ($module::INPUT), setup = input, teardown = drop_it)]
        fn $lookup(input: &'static [u8]) -> (usize, SliceReader<'static, Csv>) {
            let mut parser = build(input);
            let found = parser
                .header_index($module::LAST)
                .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                .expect("the last column is present");
            assert_eq!(found, $module::FIELDS - 1, "benchmark resolved the wrong column");
            (black_box(found), parser)
        }

        #[apply(benchmark!)]
        #[metabench::benchmark($csv_construct_identity, STARTUP, $csv_construct_label)]
        #[bench::w(args = ($module::INPUT), setup = input, teardown = drop_it)]
        fn $csv_construct(input: &'static [u8]) -> CsvReader {
            black_box(build_csv(input))
        }

        #[apply(benchmark!)]
        #[metabench::benchmark($csv_first_identity, STARTUP, $csv_first_label)]
        #[bench::w(args = ($module::INPUT), setup = input, teardown = drop_it)]
        fn $csv_first(input: &'static [u8]) -> (usize, CsvReader) {
            let mut reader = build_csv(input);
            let mut record = ::csv::ByteRecord::new();
            let read = reader
                .read_byte_record(&mut record)
                .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
            assert!(read, "the corpus holds two records");
            assert_eq!(record.len(), $module::FIELDS, "benchmark read the wrong record");
            (black_box(record.len()), reader)
        }
    };
}

cases!(
    (CONSTRUCT_6, construct_6, "construct_6"),
    (HEADLESS_6, headless_6, "headless_6"),
    (FIRST_6, first_6, "first_6"),
    (LOOKUP_6, lookup_6, "lookup_6"),
    (CSV_CONSTRUCT_6, csv_construct_6, "csv_construct_6"),
    (CSV_FIRST_6, csv_first_6, "csv_first_6"),
    w6
);
cases!(
    (CONSTRUCT_20, construct_20, "construct_20"),
    (HEADLESS_20, headless_20, "headless_20"),
    (FIRST_20, first_20, "first_20"),
    (LOOKUP_20, lookup_20, "lookup_20"),
    (CSV_CONSTRUCT_20, csv_construct_20, "csv_construct_20"),
    (CSV_FIRST_20, csv_first_20, "csv_first_20"),
    w20
);
cases!(
    (CONSTRUCT_60, construct_60, "construct_60"),
    (HEADLESS_60, headless_60, "headless_60"),
    (FIRST_60, first_60, "first_60"),
    (LOOKUP_60, lookup_60, "lookup_60"),
    (CSV_CONSTRUCT_60, csv_construct_60, "csv_construct_60"),
    (CSV_FIRST_60, csv_first_60, "csv_first_60"),
    w60
);
cases!(
    (CONSTRUCT_200, construct_200, "construct_200"),
    (HEADLESS_200, headless_200, "headless_200"),
    (FIRST_200, first_200, "first_200"),
    (LOOKUP_200, lookup_200, "lookup_200"),
    (CSV_CONSTRUCT_200, csv_construct_200, "csv_construct_200"),
    (CSV_FIRST_200, csv_first_200, "csv_first_200"),
    w200
);

// Build two parsers, so that differencing against `construct` separates a
// per-parser cost from any one-time initialization the first one pays. Both
// cases below are width-independent — `construct` measures the same number at
// every width — so one width is enough to answer the question.
#[apply(benchmark!)]
#[metabench::benchmark(CONSTRUCT_TWICE, STARTUP, "construct_twice")]
#[bench::once(args = (w6::INPUT), setup = input, teardown = drop_it)]
fn construct_twice(input: &'static [u8]) -> (SliceReader<'static, Csv>, SliceReader<'static, Csv>) {
    (black_box(build(input)), black_box(build(input)))
}

#[apply(benchmark!)]
#[metabench::benchmark(CSV_CONSTRUCT_TWICE, STARTUP, "csv_construct_twice")]
#[bench::once(args = (w6::INPUT), setup = input, teardown = drop_it)]
fn csv_construct_twice(input: &'static [u8]) -> (CsvReader, CsvReader) {
    (black_box(build_csv(input)), black_box(build_csv(input)))
}

suite!(
    CONSTRUCT_6,
    HEADLESS_6,
    FIRST_6,
    LOOKUP_6,
    CSV_CONSTRUCT_6,
    CSV_FIRST_6,
    CONSTRUCT_20,
    HEADLESS_20,
    FIRST_20,
    LOOKUP_20,
    CSV_CONSTRUCT_20,
    CSV_FIRST_20,
    CONSTRUCT_60,
    HEADLESS_60,
    FIRST_60,
    LOOKUP_60,
    CSV_CONSTRUCT_60,
    CSV_FIRST_60,
    CONSTRUCT_200,
    HEADLESS_200,
    FIRST_200,
    LOOKUP_200,
    CSV_CONSTRUCT_200,
    CSV_FIRST_200,
    CONSTRUCT_TWICE,
    CSV_CONSTRUCT_TWICE,
);
