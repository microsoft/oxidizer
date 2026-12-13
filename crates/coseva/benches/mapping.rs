// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What resolving a field mapping and skipping unnamed columns cost as the
//! header widens, the name-resolution and unnamed-column axes move.
//!
//! Three questions live here, each in its own group, because each is a different
//! kind of work and mixing them would blur both.
//!
//! # `mapping`: resolving names against a wide header
//!
//! Resolving each of `k` named fields by scanning all `n` headers costs
//! `k × n` — quadratic in the width when a struct grows with its data. Past a
//! measured product the resolver hashes the headers once and probes instead, so
//! naming every column is linear in the width rather than quadratic.
//!
//! [`FieldProjection::from_headers`] is the public face of that decision — it
//! runs the same width test and the same hash-probe the typed-decode mapping
//! runs — so it is the vehicle here, parameterized by width without hand-writing
//! a two-hundred-field struct for every point.
//!
//! * `map_all` names every column, the shape the scan is quadratic in. At 8
//!   columns the product stays under the threshold and it scans; at 64, 100 and
//!   200 it crosses and resolves through the index. Read down its rows *per
//!   column*: an indexed resolution that is linear in the width holds a flat
//!   per-column cost as the width grows, where a scan's per-column cost climbs
//!   with it. This is the row that shows the quadratic does not bite.
//! * `map_one` names a single column, one scan across the whole header — the
//!   cost of touching every header once, without the per-name work the wide
//!   struct multiplies. It is the linear reference the all-fields row is read
//!   against.
//! * `map_two` names the first and last column, the sparse projection that must
//!   *stay* on the scan regardless of header width, so this is the
//!   guard that widening the fast path did not slow the two-of-many case down.
//!   Its per-name scan cost climbing with the width is the very slope the
//!   indexed `map_all` flattens, read here on a case that keeps the scan.
//!   One- and two-name scans consume bounded header iterators directly and
//!   store their positions inline without an allocation. Removing their temporary
//!   collections saves 37–42% on `map_one` and 24–29% on `map_two`; removing
//!   the redundant borrowed-slice copies from the collected fallback saves
//!   1–10% on `map_all`.
//!
//! The calibrated crossover keeps three-name mappings linear through a product
//! of 1,024. Four or more names use the index above 384. Five names against
//! 100 headers cost 17,001 instructions instead of 21,577. Eight names against
//! 50 headers cost 9,215 instead of 17,731. One name against 2,048 headers and
//! two against 1,024 headers both allocate zero bytes.
//! Inline storage adds a selection branch when projecting each record.
//! The byte and text cases cost 147 instructions per record instead of 144.
//!
//! # `wide_select`: selecting fields from narrow and wide records
//!
//! Serde visitors receive every column on every record. A visitor can choose
//! different columns based on the values in each record.
//!
//! * `select_two_wide` deserializes two of two hundred columns — `c000` and the
//!   last. Read `rows_1000` against `rows_100`:
//!   the per-record figure is their difference over 900, which cancels the
//!   startup cost of the first record.
//! * `select_two_narrow` deserializes two of six columns. It measures the same
//!   field selection with a narrower header.
//!
//! # `projection`: applying a resolved projection to every record
//!
//! Name resolution happens once, but a projection is applied to every record.
//! These cases reuse a two-column projection over a two-hundred-column record
//! and consume both fields through the owned byte, owned text and lending byte
//! surfaces. The owned cases isolate projection traversal; the lending case
//! includes the parser work required to create a valid borrowed `Record`, so it
//! protects that end-to-end public path. Read `rows_1000` against `rows_100`:
//! their difference over 900 is the steady-state cost per record with setup and
//! resolution cancelled.
//!
//! # Reading the numbers
//!
//! Callgrind instruction counts. Within `mapping` each row is one resolution,
//! so the rows compare directly. Within `wide_select` and `projection`, per
//! record is `(rows_1000 - rows_100) / 900`, the same fixed-cost cancellation
//! the other width suites use. As every file here warns, numbers are comparable
//! within this table and not across files.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;

use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use coseva::{ByteRecord, FieldProjection, TextRecord};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const MAPPING: &str = "mapping";
const WIDE_SELECT: &str = "wide_select";
const PROJECTION: &str = "projection";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this file builds its own header-swept corpus")]
mod fixture;

#[path = "fixed_width.rs"]
#[expect(dead_code, reason = "each width suite uses only its headed or headless corpus helpers")]
mod fixed_width;

use fixed_width::value;
use fixture::drop_it;

/// Build a header record `c000..cNNN` of the requested width in setup so only
/// the name resolution that follows is measured.
///
/// Header-resolution cases use a minimum of three digits, extending to four
/// above 1,000 columns rather than truncating names.
fn header_record(width: usize) -> ByteRecord {
    ByteRecord::from((0..width).map(|column| format!("c{column:03}").into_bytes()).collect::<Vec<_>>())
}

/// A header and every one of its column names, the all-fields shape that is
/// quadratic before the indexed path.
fn all_state(width: usize) -> (ByteRecord, Vec<String>) {
    (header_record(width), (0..width).map(|column| format!("c{column:03}")).collect())
}

/// A header and a single column name, one scan of the whole header.
fn one_state(width: usize) -> (ByteRecord, Vec<String>) {
    (header_record(width), vec![format!("c{:03}", width - 1)])
}

/// A header and its first and last column name, the sparse projection that must
/// stay on the scan.
fn two_state(width: usize) -> (ByteRecord, Vec<String>) {
    (header_record(width), vec!["c000".to_owned(), format!("c{:03}", width - 1)])
}

fn sparse_state((width, count): (usize, usize)) -> (ByteRecord, Vec<String>) {
    let names = (0..count)
        .map(|column| format!("c{:03}", column * (width - 1) / (count - 1)))
        .collect();
    (header_record(width), names)
}

/// Resolve `names` against `headers`, the one thing every `mapping` case
/// measures.
type MappingResult = (FieldProjection, ByteRecord, Vec<String>);

fn resolve(state: (ByteRecord, Vec<String>)) -> MappingResult {
    let (headers, names) = state;
    let projection = FieldProjection::from_headers(black_box(&headers), black_box(&names).iter().map(String::as_str))
        .unwrap_or_else(|error| panic!("benchmark projection failed: {error}"));
    (black_box(projection), headers, names)
}

fn mapping_teardown((projection, headers, names): MappingResult) {
    assert_eq!(projection.len(), names.len());
    for (&index, name) in projection.indices().iter().zip(&names) {
        assert_eq!(headers.get(index), Some(name.as_bytes()), "benchmark resolved the wrong column");
    }
}

#[apply(benchmark!)]
#[metabench::benchmark(MAP_ALL, MAPPING, "map_all")]
#[bench::w8(args = (8_usize), setup = all_state, teardown = mapping_teardown)]
#[bench::w64(args = (64_usize), setup = all_state, teardown = mapping_teardown)]
#[bench::w100(args = (100_usize), setup = all_state, teardown = mapping_teardown)]
#[bench::w200(args = (200_usize), setup = all_state, teardown = mapping_teardown)]
fn map_all(state: (ByteRecord, Vec<String>)) -> MappingResult {
    resolve(state)
}

// Representative low (`w64`) and high (`w2048`, also the documented
// zero-allocation checkpoint) widths for the inline one-name scan.
#[apply(benchmark!)]
#[metabench::benchmark(MAP_ONE, MAPPING, "map_one")]
#[bench::w64(args = (64_usize), setup = one_state, teardown = mapping_teardown)]
#[bench::w2048(args = (2048_usize), setup = one_state, teardown = mapping_teardown)]
fn map_one(state: (ByteRecord, Vec<String>)) -> MappingResult {
    resolve(state)
}

// Representative low (`w100`), zero-allocation checkpoint (`w1024`), and high
// (`w2048`) widths for the inline two-name scan.
#[apply(benchmark!)]
#[metabench::benchmark(MAP_TWO, MAPPING, "map_two")]
#[bench::w100(args = (100_usize), setup = two_state, teardown = mapping_teardown)]
#[bench::w1024(args = (1024_usize), setup = two_state, teardown = mapping_teardown)]
#[bench::w2048(args = (2048_usize), setup = two_state, teardown = mapping_teardown)]
fn map_two(state: (ByteRecord, Vec<String>)) -> MappingResult {
    resolve(state)
}

fn resolve_filtered(state: (ByteRecord, Vec<String>)) -> MappingResult {
    let (headers, names) = state;
    let projection = FieldProjection::from_headers(
        black_box(&headers),
        black_box(&names).iter().map(String::as_str).filter(|_| black_box(true)),
    )
    .unwrap_or_else(|error| panic!("benchmark projection failed: {error}"));
    (black_box(projection), headers, names)
}

#[apply(benchmark!)]
#[metabench::benchmark(MAP_ONE_FILTERED, MAPPING, "map_one_filtered")]
#[bench::w64(args = (64_usize), setup = one_state, teardown = mapping_teardown)]
#[bench::w2048(args = (2048_usize), setup = one_state, teardown = mapping_teardown)]
fn map_one_filtered(state: (ByteRecord, Vec<String>)) -> MappingResult {
    resolve_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(MAP_TWO_FILTERED, MAPPING, "map_two_filtered")]
#[bench::w100(args = (100_usize), setup = two_state, teardown = mapping_teardown)]
#[bench::w1024(args = (1024_usize), setup = two_state, teardown = mapping_teardown)]
fn map_two_filtered(state: (ByteRecord, Vec<String>)) -> MappingResult {
    resolve_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(MAP_SPARSE, MAPPING, "map_sparse")]
#[bench::three_w100(args = ((100_usize, 3_usize)), setup = sparse_state, teardown = mapping_teardown)]
#[bench::three_w200(args = ((200_usize, 3_usize)), setup = sparse_state, teardown = mapping_teardown)]
#[bench::four_w100(args = ((100_usize, 4_usize)), setup = sparse_state, teardown = mapping_teardown)]
#[bench::five_w100(args = ((100_usize, 5_usize)), setup = sparse_state, teardown = mapping_teardown)]
#[bench::eight_w50(args = ((50_usize, 8_usize)), setup = sparse_state, teardown = mapping_teardown)]
#[bench::eight_w64(args = ((64_usize, 8_usize)), setup = sparse_state, teardown = mapping_teardown)]
fn map_sparse(state: (ByteRecord, Vec<String>)) -> MappingResult {
    resolve(state)
}

/// Parser state for the `wide_select` two-column Serde selection cases.
type SliceState = (SliceReader<'static, Csv>, &'static [u8]);

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord)
}

/// Build one width's corpus, its two-column decode target, and its measured
/// bodies.
///
/// A macro rather than const generics because the decode target names its own
/// last column, and a field name cannot be computed from a const parameter.
macro_rules! wide {
    ($module:ident, $columns:literal, $last:ident, $last_index:literal) => {
        mod $module {
            use std::hint::black_box;

            use coseva::format::Csv;
            use coseva::stream::adapters::SliceReader;

            use crate::fixed_width::{VALUE_LEN, headed_corpus, header, header_len, row, row_len, value};
            use crate::{SliceState, options};

            const COLUMNS: usize = $columns;
            const HEADER_LEN: usize = header_len(COLUMNS);
            const ROW_LEN: usize = row_len(COLUMNS);

            static HEADER: [u8; HEADER_LEN] = header::<COLUMNS, HEADER_LEN>();
            static ROW: [u8; ROW_LEN] = row::<COLUMNS, ROW_LEN>();

            static BUF_100: [u8; HEADER_LEN + ROW_LEN * 100] = headed_corpus(&HEADER, &ROW);
            static BUF_1000: [u8; HEADER_LEN + ROW_LEN * 1000] = headed_corpus(&HEADER, &ROW);

            pub(super) static ROWS_100: &[u8] = &BUF_100;
            pub(super) static ROWS_1000: &[u8] = &BUF_1000;

            /// The first and last column of this width, borrowed rather than
            /// owned so no case allocates per record.
            #[derive(serde::Deserialize)]
            struct Pick<'input> {
                c000: &'input str,
                $last: u64,
            }

            /// Timed aggregate per record: the length of the borrowed first
            /// column plus the parsed last column. Exact field values are
            /// verified outside timing in [`verify`].
            const PER_RECORD: u64 = VALUE_LEN as u64 + value($last_index);

            pub(super) fn rows_in(input: &[u8]) -> usize {
                (input.len() - HEADER_LEN) / ROW_LEN
            }

            /// Check the timed aggregate (`c000.len() + last`) across all rows.
            ///
            /// Exact borrowed `c000` content and last-column values are checked
            /// outside the timed region by [`verify`].
            fn check_aggregate(total: u64, input: &[u8]) -> u64 {
                let expected = rows_in(input) as u64 * PER_RECORD;
                assert_eq!(total, expected, "benchmark timed aggregate mismatched");
                total
            }

            /// Untimed teardown that replays `input` and asserts the exact
            /// borrowed `c000` value (`"10000"`) and exact last-column value on
            /// every record.
            pub(super) fn verify((_total, parser, input): (u64, SliceReader<'static, Csv>, &'static [u8])) {
                drop(parser);
                let mut verifier =
                    SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
                let mut count = 0_usize;
                while let Some(mut line) = verifier
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark verification failed: {error}"))
                {
                    let row: Pick<'_> = line
                        .deserialized()
                        .unwrap_or_else(|error| panic!("benchmark verification failed: {error}"));
                    assert_eq!(row.c000, "10000", "benchmark borrowed the wrong c000 column");
                    assert_eq!(row.$last, value($last_index), "benchmark decoded the wrong last column");
                    count += 1;
                }
                assert_eq!(count, rows_in(input), "benchmark verified the wrong number of rows");
            }

            pub(super) fn state(input: &'static [u8]) -> SliceState {
                let parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
                (parser, input)
            }

            pub(super) fn run(state: SliceState) -> (u64, SliceReader<'static, Csv>, &'static [u8]) {
                let (mut parser, input) = state;
                let mut total = 0_u64;
                while let Some(mut line) = parser
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                {
                    let row: Pick<'_> = line
                        .deserialized()
                        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                    total = total.wrapping_add(row.c000.len() as u64 + row.$last);
                }
                (black_box(check_aggregate(total, input)), parser, input)
            }
        }
    };
}

wide!(narrow, 6, c005, 5);
wide!(wide200, 200, c199, 199);

#[apply(benchmark!)]
#[metabench::benchmark(SELECT_TWO_NARROW, WIDE_SELECT, "select_two_narrow")]
#[bench::rows_100(args = (narrow::ROWS_100), setup = narrow::state, teardown = narrow::verify)]
#[bench::rows_1000(args = (narrow::ROWS_1000), setup = narrow::state, teardown = narrow::verify)]
fn select_two_narrow(state: SliceState) -> (u64, SliceReader<'static, Csv>, &'static [u8]) {
    narrow::run(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(SELECT_TWO_WIDE, WIDE_SELECT, "select_two_wide")]
#[bench::rows_100(args = (wide200::ROWS_100), setup = wide200::state, teardown = wide200::verify)]
#[bench::rows_1000(args = (wide200::ROWS_1000), setup = wide200::state, teardown = wide200::verify)]
fn select_two_wide(state: SliceState) -> (u64, SliceReader<'static, Csv>, &'static [u8]) {
    wide200::run(state)
}

/// Column count for the per-record resolved-projection benchmarks (`projection` group).
const PROJECTION_COLUMNS: usize = 200;

fn projection_bytes() -> Vec<Vec<u8>> {
    (0..PROJECTION_COLUMNS)
        .map(|column| value(column).to_string().into_bytes())
        .collect()
}

fn projection_checksum<'field>(fields: impl Iterator<Item = Option<&'field [u8]>>) -> u64 {
    let mut checksum = 0_u64;
    for field in fields {
        for &byte in field.unwrap_or_else(|| panic!("benchmark projection missed a field")) {
            checksum = checksum.wrapping_mul(257).wrapping_add(u64::from(byte));
        }
        checksum = checksum.wrapping_mul(257).wrapping_add(u64::MAX);
    }
    checksum
}

fn check_projection(total: u64, rows: usize) -> u64 {
    let expected = projection_checksum([Some(&b"10000"[..]), Some(&b"37263"[..])].into_iter());
    assert_eq!(total, expected.wrapping_mul(rows as u64), "benchmark projected the wrong fields");
    total
}

type ByteProjectionState = (Vec<ByteRecord>, FieldProjection);

fn byte_projection_state(rows: usize) -> ByteProjectionState {
    let record = ByteRecord::from(projection_bytes());
    (vec![record; rows], FieldProjection::new([0, PROJECTION_COLUMNS - 1]))
}

#[apply(benchmark!)]
#[metabench::benchmark(PROJECT_BYTE_RECORD, PROJECTION, "project_byte_record")]
#[bench::rows_100(args = (100_usize), setup = byte_projection_state, teardown = drop_it)]
#[bench::rows_1000(args = (1_000_usize), setup = byte_projection_state, teardown = drop_it)]
fn project_byte_record(state: ByteProjectionState) -> (u64, Vec<ByteRecord>, FieldProjection) {
    let (records, projection) = state;
    let mut total = 0_u64;
    for record in &records {
        total = total.wrapping_add(projection_checksum(record.project(&projection)));
    }
    (black_box(check_projection(total, records.len())), records, projection)
}

type TextProjectionState = (Vec<TextRecord>, FieldProjection);

fn text_projection_state(rows: usize) -> TextProjectionState {
    let fields = projection_bytes()
        .into_iter()
        .map(|field| String::from_utf8(field).unwrap_or_else(|error| panic!("invalid benchmark field: {error}")))
        .collect::<Vec<_>>();
    let record = TextRecord::from(fields);
    (vec![record; rows], FieldProjection::new([0, PROJECTION_COLUMNS - 1]))
}

#[apply(benchmark!)]
#[metabench::benchmark(PROJECT_TEXT_RECORD, PROJECTION, "project_text_record")]
#[bench::rows_100(args = (100_usize), setup = text_projection_state, teardown = drop_it)]
#[bench::rows_1000(args = (1_000_usize), setup = text_projection_state, teardown = drop_it)]
fn project_text_record(state: TextProjectionState) -> (u64, Vec<TextRecord>, FieldProjection) {
    let (records, projection) = state;
    let mut total = 0_u64;
    for record in &records {
        total = total.wrapping_add(projection_checksum(
            record.project(&projection).map(|field| field.map(str::as_bytes)),
        ));
    }
    (black_box(check_projection(total, records.len())), records, projection)
}

type LendingProjectionState = (SliceReader<'static, Csv>, FieldProjection, &'static [u8]);

fn lending_projection_state(input: &'static [u8]) -> LendingProjectionState {
    (
        SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}")),
        FieldProjection::new([0, PROJECTION_COLUMNS - 1]),
        input,
    )
}

#[apply(benchmark!)]
#[metabench::benchmark(PROJECT_LENDING_RECORD, PROJECTION, "project_lending_record")]
#[bench::rows_100(args = (wide200::ROWS_100), setup = lending_projection_state, teardown = drop_it)]
#[bench::rows_1000(args = (wide200::ROWS_1000), setup = lending_projection_state, teardown = drop_it)]
fn project_lending_record(state: LendingProjectionState) -> (u64, SliceReader<'static, Csv>, FieldProjection) {
    let (mut parser, projection, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(projection_checksum(record.project(&projection)));
    }
    let rows = wide200::rows_in(input);
    (black_box(check_projection(total, rows)), parser, projection)
}

suite!(
    MAP_ALL,
    MAP_ONE,
    MAP_TWO,
    MAP_ONE_FILTERED,
    MAP_TWO_FILTERED,
    MAP_SPARSE,
    SELECT_TWO_NARROW,
    SELECT_TWO_WIDE,
    PROJECT_BYTE_RECORD,
    PROJECT_TEXT_RECORD,
    PROJECT_LENDING_RECORD,
);
