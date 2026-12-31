// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What quoting and escaping cost, which every other table in this directory
//! quietly assumes away.
//!
//! Every other suite here reads unquoted ASCII. That makes their numbers a best
//! case. This suite is what measures the unescape
//! path, the per-field assembly routines, and a field that has to be rewritten
//! into scratch before it can be handed out.
//!
//! # Corpora and workloads
//!
//! This suite mirrors `byte_record` (same front ends, same record shape, same
//! row counts) and varies how fields are quoted and escaped across six
//! workloads:
//!
//! | Corpus     | Shape                                              | Front ends |
//! |------------|----------------------------------------------------|------------|
//! | `plain`    | Unquoted: `Boston,Massachusetts,…`                 | `slice`, `io`, `push`, `csv` |
//! | `quoted`   | Leading-quote: `"Boston","Massachusetts",…`        | `slice`, `io`, `push`, `csv` |
//! | `escaped`  | Leading-quote + escapes: `"Bo""ton","Ma""sachusetts",…` | `slice`, `io`, `push`, `csv` |
//! | `interior` | Later-quote: `Boston,"Massachusetts",…`            | `slice`, `io`, `push`, `csv` |
//! | `dense`    | All six fields quoted + escaped                    | `slice` only |
//! | `mixed`    | Four-row cycle (`plain`, `quoted`, `interior`, `escaped`) | `slice` only |
//!
//! Columns 2–5 (the four numeric/boolean columns) are identical across `plain`,
//! `quoted`, `escaped`, and `interior`, and column 0 (`Boston`) is also
//! unquoted in `plain` and `interior`, so differences between those four
//! workloads isolate quoting and unescaping of the text columns. `dense` quotes
//! and escapes all six fields to drive the vectorized whole-record parser's
//! multi-run masked escape branch on `slice`. `mixed` interleaves the four
//! controlled row shapes in sequence on `slice` so the quote-prediction counter
//! arms and decays against a moving mix of shapes.
//!
//! `interior` exists because `quoted` and `escaped` both start with a quote in
//! byte 0, whereas real files frequently quote only interior text columns.
//!
//! Unescaping `Bo""ton` yields `Bo"ton` (6 bytes, matching `Boston`), and
//! `Ma""sachusetts` yields `Ma"sachusetts` (13 bytes, matching
//! `Massachusetts`). Escaped fields differ in content while retaining the same
//! field lengths, so every workload shares the same per-record byte-length
//! checksum in the timed loop. Full field-by-field byte equality for all six
//! shapes is checked once per run during untimed setup.
//!
//! # Results
//!
//! Historical Callgrind instruction counts (`x86_64`, AVX2/BMI2, default
//! runtime dispatch). "Per record" is the marginal cost `(rows_1000 - rows_100)
//! / 900`; every case is linear within 1.4%. `mixed` is a separate `slice`-only
//! workload (4, 40, 100, and 1,000 rows) not included in this earlier table.
//!
//! | Case    | Corpus     | 1     | 10     | 100     | 1000      | Per record | vs `plain` | vs `csv` |
//! |---------|------------|-------|--------|---------|-----------|------------|------------|----------|
//! | `slice` | `plain`    | 1,136 |  8,283 |  79,050 |   787,294 |        786 |            | -27%     |
//! | `slice` | `quoted`   | 1,671 | 10,089 |  94,652 |   940,038 |        939 | +19%       | -18%     |
//! | `slice` | `interior` | 1,666 | 11,125 | 106,138 | 1,056,545 |      1,056 | +34%       | -5%      |
//! | `slice` | `escaped`  | 1,739 | 11,432 | 107,937 | 1,073,442 |      1,072 | +36%       | -15%     |
//! | `slice` | `dense`    | 1,696 | 11,821 | 113,071 | 1,125,571 |      1,125 | +43%       |          |
//! | `push`  | `plain`    | 1,839 | 12,439 |  97,080 |   944,334 |        941 |            | -12%     |
//! | `push`  | `quoted`   | 2,657 | 14,216 | 112,942 | 1,099,685 |      1,096 | +16%       | -5%      |
//! | `push`  | `interior` | 2,740 | 15,232 | 124,318 | 1,214,853 |      1,211 | +29%       | +9%      |
//! | `push`  | `escaped`  | 3,599 | 16,396 | 127,133 | 1,235,198 |      1,231 | +31%       | -2%      |
//! | `io`    | `plain`    | 1,644 | 12,513 |  99,417 |   974,498 |        972 |            | -9%      |
//! | `io`    | `quoted`   | 2,310 | 14,542 | 117,265 | 1,152,257 |      1,149 | +18%       | +0%      |
//! | `io`    | `interior` | 2,407 | 15,612 | 129,262 | 1,274,889 |      1,272 | +31%       | +15%     |
//! | `io`    | `escaped`  | 3,281 | 16,829 | 133,505 | 1,309,094 |      1,306 | +34%       | +4%      |
//! | `csv`   | `plain`    | 2,681 | 12,340 | 108,712 | 1,073,457 |      1,071 |            |          |
//! | `csv`   | `quoted`   | 2,757 | 13,112 | 116,348 | 1,149,824 |      1,148 | +7%        |          |
//! | `csv`   | `interior` | 2,719 | 12,732 | 112,536 | 1,111,616 |      1,110 | +4%        |          |
//! | `csv`   | `escaped`  | 2,865 | 14,192 | 127,172 | 1,258,000 |      1,256 | +17%       |          |
//!
//! # Quoting costs this crate about twice what it costs `csv`
//!
//! Adding quotes that need no escaping costs coseva 153 instructions per record
//! on `slice`, 155 on `push` and 177 on `io`. It costs `csv` 77. Unescaping a
//! doubled quote in each of the two text columns then costs a further 133, 135
//! and 157 against `csv`'s 108 — much closer, and the part this crate handles
//! competitively.
//!
//! So the expensive half is not the unescaping. It is that a quote costs the
//! record around it more of its fast path than it should.
//!
//! The two parsers are each better at one thing, so each does that thing. The
//! scalar parser is 46 instructions per *unquoted* field worse
//! than the kernel, because it pays a search per field where the kernel pays
//! one scan per record — routing a whole record to it because the record opens
//! with a quote costs `plain` 1,066 instructions per record against the
//! kernel's 791. So the scalar parser
//! reads the quoted head and stops at the first field that is not quoted; the
//! kernel resumes there and takes the plain tail. That is worth 9.3% on
//! `slice`, 8.1% on `push` and 8.8% on `io`, and it applies to `escaped`
//! equally since the tail after a doubled quote is just as plain.
//!
//! `interior` does not benefit from the leading-quote split, and in the table
//! above it is +34% over `plain` on `slice` (1,056 vs 786 per record).
//!
//! # Historical dispatch and inlining experiments
//!
//! The measurements below are from isolated `x86_64` Callgrind experiments
//! built separately from the main table above; whole-run totals (1,000 rows)
//! and marginal per-record counts are labeled explicitly.
//!
//! **Why one interior quote is not cheaper than two leading ones** (marginal
//! instructions per record, forced-scalar vs adaptive countdown dispatch):
//! `interior` has half as many quoted fields as `quoted`, and on `csv` it is
//! cheaper (1,110 vs 1,148 per record). When byte 0 is not a quote,
//! `parse_owned_record` starts `try_parse_owned_plain`, scans a block, consumes
//! field 0, and bails to `try_parse_owned_tail`. Forcing every record onto the
//! scalar parser puts `interior` at 1,165 and `quoted` at 1,164 per record.
//! Adding a decaying bail countdown puts `interior` at 1,051 on `slice`, 1,207
//! on `push`, and 1,267 on `io` (marginal per record), costing unquoted corpora
//! 0.5% to 0.8% for the prediction load/branch and 5,778 total instructions for
//! a single isolated quoted row in a 100,000-row plain file.
//!
//! **Why the interior-handoff helpers stay `#[inline(never)]`** (whole-run
//! 1,000-row `slice` totals from a dedicated handoff build, not directly
//! interchangeable with the main table): keeping the interior-prefix and resume
//! helpers out of line measures 1,014,204 total instructions for `interior`
//! against a matching 932,652 total for `quoted` (an 8.75% gap) while keeping
//! `plain` flat. Inlining them narrows the gap to 3.4% but regresses `plain` by
//! 0.51%.
//!
//! **Whole-record scalar fallback for multi-run rows**: rows with several
//! separated quote runs switch the prediction's function pointer to the
//! whole-record scalar parser, leaving `interior` untouched and saving ~15% on
//! the spreadsheet matrix shape in an isolated buffered build.
//!
//! # Why the fixed costs look worse than the plain suite's
//!
//! The `1` column is larger here than in `byte_record` for the buffered front
//! ends. That is header-free startup plus one record over a corpus whose rows
//! are wider, and at one record the fixed cost dominates entirely; it is not a
//! per-record result and should not be read as one. The `startup` suite is
//! where fixed cost is measured on purpose.
//!
//! # What this does not measure
//!
//! Fields containing a delimiter or a newline inside quotes. Those change which
//! branch the scanner takes rather than how much a field costs to assemble.
//! `dialects` covers activated read policies and `encode` covers activated
//! write quoting and escaping.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::io::Cursor;
use std::sync::Once;

use coseva::ByteRecord;
use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const QUOTED: &str = "quoted";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this file builds its own quoted corpora")]
mod fixture;

#[path = "quoted_corpus.rs"]
mod quoted_corpus;

use fixture::{BUFFER, FIELD_BYTES, FIELDS, drop_it};
use quoted_corpus::{
    DENSE_1, DENSE_10, DENSE_100, DENSE_1000, DENSE_LEN, DENSE_ROW, ESCAPED_1, ESCAPED_10, ESCAPED_100, ESCAPED_1000, ESCAPED_LEN,
    ESCAPED_ROW, EXPECTED_DENSE_FIELDS, EXPECTED_ESCAPED_FIELDS, EXPECTED_MIXED_CYCLE, EXPECTED_PLAIN_FIELDS, INTERIOR_1, INTERIOR_10,
    INTERIOR_100, INTERIOR_1000, INTERIOR_ROW, MIXED_4, MIXED_40, MIXED_100, MIXED_1000, PLAIN_1, PLAIN_10, PLAIN_100, PLAIN_1000,
    PLAIN_ROW, QUOTED_1, QUOTED_10, QUOTED_100, QUOTED_1000, QUOTED_ROW,
};

/// A corpus and the number of records in it, since the row width now varies.
type Input = (&'static [u8], usize);

static P1: Input = (&PLAIN_1, 1);
static P10: Input = (&PLAIN_10, 10);
static P100: Input = (&PLAIN_100, 100);
static P1000: Input = (&PLAIN_1000, 1000);

static Q1: Input = (&QUOTED_1, 1);
static Q10: Input = (&QUOTED_10, 10);
static Q100: Input = (&QUOTED_100, 100);
static Q1000: Input = (&QUOTED_1000, 1000);

static E1: Input = (&ESCAPED_1, 1);
static E10: Input = (&ESCAPED_10, 10);
static E100: Input = (&ESCAPED_100, 100);
static E1000: Input = (&ESCAPED_1000, 1000);

static D1: Input = (&DENSE_1, 1);
static D10: Input = (&DENSE_10, 10);
static D100: Input = (&DENSE_100, 100);
static D1000: Input = (&DENSE_1000, 1000);

static I1: Input = (&INTERIOR_1, 1);
static I10: Input = (&INTERIOR_10, 10);
static I100: Input = (&INTERIOR_100, 100);
static I1000: Input = (&INTERIOR_1000, 1000);

static M4: Input = (&MIXED_4, 4);
static M40: Input = (&MIXED_40, 40);
static M100: Input = (&MIXED_100, 100);
static M1000: Input = (&MIXED_1000, 1000);

/// Assert the timed aggregate field-byte count matches every record's decoded
/// width.
///
/// Escaped fields differ in content while retaining their decoded lengths, so
/// all six corpora share one aggregate-length guard inside the timed loop; full
/// field-by-field content validation runs once during untimed setup.
fn check(total: u64, rows: usize) -> u64 {
    let expected = rows as u64 * FIELD_BYTES;
    assert_eq!(total, expected, "benchmark parsed the wrong fields");
    total
}

fn verify_row_fields(input: &[u8], expected_rows: &[[&[u8]; FIELDS]], label: &str) {
    let mut parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut record = record();
    for (row_index, expected) in expected_rows.iter().enumerate() {
        let mut line = parser
            .next_line()
            .unwrap_or_else(|error| panic!("{label} oracle failed: {error}"))
            .unwrap_or_else(|| panic!("{label} oracle stopped before row {row_index}"));
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("{label} oracle failed: {error}"));
        assert_eq!(record.len(), FIELDS, "{label} row {row_index} wrong field count");
        for (col, expected_field) in expected.iter().enumerate() {
            assert_eq!(record.get(col), Some(*expected_field), "{label} row {row_index} field {col}");
        }
    }
    assert!(
        parser
            .next_line()
            .unwrap_or_else(|error| panic!("{label} oracle failed at EOF: {error}"))
            .is_none(),
        "{label} oracle parsed extra rows"
    );
}

fn verify_corpora_once() {
    static VERIFIED: Once = Once::new();
    VERIFIED.call_once(|| {
        verify_row_fields(PLAIN_ROW, &[EXPECTED_PLAIN_FIELDS], "plain");
        verify_row_fields(QUOTED_ROW, &[EXPECTED_PLAIN_FIELDS], "quoted");
        verify_row_fields(INTERIOR_ROW, &[EXPECTED_PLAIN_FIELDS], "interior");
        verify_row_fields(ESCAPED_ROW, &[EXPECTED_ESCAPED_FIELDS], "escaped");
        verify_row_fields(DENSE_ROW, &[EXPECTED_DENSE_FIELDS], "dense");
        verify_row_fields(&MIXED_4, &EXPECTED_MIXED_CYCLE, "mixed");
    });
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER)
}

/// A record buffer wide enough for the corpus, so no case grows one while
/// being measured.
fn record() -> ByteRecord {
    ByteRecord::with_capacity(FIELDS, DENSE_LEN)
}

type SliceState = (SliceReader<'static, Csv>, ByteRecord, usize);
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord, usize);
type PushState = (ByteReader<Csv>, ByteRecord, &'static [u8], usize);
type CsvState = (::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, usize);

fn slice_state(input: Input) -> SliceState {
    verify_corpora_once();
    let (bytes, rows) = input;
    let parser = SliceReader::<Csv>::new(bytes, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), rows)
}

fn io_state(input: Input) -> IoState {
    verify_corpora_once();
    let (bytes, rows) = input;
    let parser = IoReader::<_, Csv>::new(Cursor::new(bytes), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), rows)
}

fn push_state(input: Input) -> PushState {
    verify_corpora_once();
    let (bytes, rows) = input;
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), bytes, rows)
}

// The generated benchmark module below takes the `csv` name, so the crate
// itself is reached through an absolute path everywhere in this file.
fn csv_state(input: Input) -> CsvState {
    verify_corpora_once();
    let (bytes, rows) = input;
    let reader = ::csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(bytes));
    (reader, ::csv::ByteRecord::with_capacity(ESCAPED_LEN, FIELDS), rows)
}

fn sum(record: &ByteRecord) -> u64 {
    let mut total = 0_u64;
    for index in 0..record.len() {
        total = total.wrapping_add(record.get(index).map_or(0, <[u8]>::len) as u64);
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE, QUOTED, "slice")]
#[bench::plain_1(args = (P1), setup = slice_state, teardown = drop_it)]
#[bench::plain_10(args = (P10), setup = slice_state, teardown = drop_it)]
#[bench::plain_100(args = (P100), setup = slice_state, teardown = drop_it)]
#[bench::plain_1000(args = (P1000), setup = slice_state, teardown = drop_it)]
#[bench::quoted_1(args = (Q1), setup = slice_state, teardown = drop_it)]
#[bench::quoted_10(args = (Q10), setup = slice_state, teardown = drop_it)]
#[bench::quoted_100(args = (Q100), setup = slice_state, teardown = drop_it)]
#[bench::quoted_1000(args = (Q1000), setup = slice_state, teardown = drop_it)]
#[bench::escaped_1(args = (E1), setup = slice_state, teardown = drop_it)]
#[bench::escaped_10(args = (E10), setup = slice_state, teardown = drop_it)]
#[bench::escaped_100(args = (E100), setup = slice_state, teardown = drop_it)]
#[bench::escaped_1000(args = (E1000), setup = slice_state, teardown = drop_it)]
#[bench::interior_1(args = (I1), setup = slice_state, teardown = drop_it)]
#[bench::interior_10(args = (I10), setup = slice_state, teardown = drop_it)]
#[bench::interior_100(args = (I100), setup = slice_state, teardown = drop_it)]
#[bench::interior_1000(args = (I1000), setup = slice_state, teardown = drop_it)]
#[bench::dense_1(args = (D1), setup = slice_state, teardown = drop_it)]
#[bench::dense_10(args = (D10), setup = slice_state, teardown = drop_it)]
#[bench::dense_100(args = (D100), setup = slice_state, teardown = drop_it)]
#[bench::dense_1000(args = (D1000), setup = slice_state, teardown = drop_it)]
#[bench::mixed_4(args = (M4), setup = slice_state, teardown = drop_it)]
#[bench::mixed_40(args = (M40), setup = slice_state, teardown = drop_it)]
#[bench::mixed_100(args = (M100), setup = slice_state, teardown = drop_it)]
#[bench::mixed_1000(args = (M1000), setup = slice_state, teardown = drop_it)]
fn slice(state: SliceState) -> (u64, SliceReader<'static, Csv>, ByteRecord) {
    let (mut parser, mut record, rows) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, rows)), parser, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO, QUOTED, "io")]
#[bench::plain_1(args = (P1), setup = io_state, teardown = drop_it)]
#[bench::plain_10(args = (P10), setup = io_state, teardown = drop_it)]
#[bench::plain_100(args = (P100), setup = io_state, teardown = drop_it)]
#[bench::plain_1000(args = (P1000), setup = io_state, teardown = drop_it)]
#[bench::quoted_1(args = (Q1), setup = io_state, teardown = drop_it)]
#[bench::quoted_10(args = (Q10), setup = io_state, teardown = drop_it)]
#[bench::quoted_100(args = (Q100), setup = io_state, teardown = drop_it)]
#[bench::quoted_1000(args = (Q1000), setup = io_state, teardown = drop_it)]
#[bench::escaped_1(args = (E1), setup = io_state, teardown = drop_it)]
#[bench::escaped_10(args = (E10), setup = io_state, teardown = drop_it)]
#[bench::escaped_100(args = (E100), setup = io_state, teardown = drop_it)]
#[bench::escaped_1000(args = (E1000), setup = io_state, teardown = drop_it)]
#[bench::interior_1(args = (I1), setup = io_state, teardown = drop_it)]
#[bench::interior_10(args = (I10), setup = io_state, teardown = drop_it)]
#[bench::interior_100(args = (I100), setup = io_state, teardown = drop_it)]
#[bench::interior_1000(args = (I1000), setup = io_state, teardown = drop_it)]
fn io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord) {
    let (mut parser, mut record, rows) = state;
    let mut total = 0_u64;
    while parser
        .read_byte_record_into(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, rows)), parser, record)
}

// `finish` stays inside the measured region because it signals EOF once per
// stream, even for these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH, QUOTED, "push")]
#[bench::plain_1(args = (P1), setup = push_state, teardown = drop_it)]
#[bench::plain_10(args = (P10), setup = push_state, teardown = drop_it)]
#[bench::plain_100(args = (P100), setup = push_state, teardown = drop_it)]
#[bench::plain_1000(args = (P1000), setup = push_state, teardown = drop_it)]
#[bench::quoted_1(args = (Q1), setup = push_state, teardown = drop_it)]
#[bench::quoted_10(args = (Q10), setup = push_state, teardown = drop_it)]
#[bench::quoted_100(args = (Q100), setup = push_state, teardown = drop_it)]
#[bench::quoted_1000(args = (Q1000), setup = push_state, teardown = drop_it)]
#[bench::escaped_1(args = (E1), setup = push_state, teardown = drop_it)]
#[bench::escaped_10(args = (E10), setup = push_state, teardown = drop_it)]
#[bench::escaped_100(args = (E100), setup = push_state, teardown = drop_it)]
#[bench::escaped_1000(args = (E1000), setup = push_state, teardown = drop_it)]
#[bench::interior_1(args = (I1), setup = push_state, teardown = drop_it)]
#[bench::interior_10(args = (I10), setup = push_state, teardown = drop_it)]
#[bench::interior_100(args = (I100), setup = push_state, teardown = drop_it)]
#[bench::interior_1000(args = (I1000), setup = push_state, teardown = drop_it)]
fn push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ByteRecord) {
    let (mut parser, mut record, input, rows) = state;
    let mut total = 0_u64;
    for slice in input.chunks(BUFFER) {
        let mut items = parser.push(slice).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain(&mut tail, &mut record));
    (black_box(check(total, rows)), tail, record)
}

fn drain<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>, record: &mut ByteRecord) -> u64 {
    let mut total = 0_u64;
    while items
        .read_byte_record_into(record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        total = total.wrapping_add(sum(record));
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(CSV, QUOTED, "csv")]
#[bench::plain_1(args = (P1), setup = csv_state, teardown = drop_it)]
#[bench::plain_10(args = (P10), setup = csv_state, teardown = drop_it)]
#[bench::plain_100(args = (P100), setup = csv_state, teardown = drop_it)]
#[bench::plain_1000(args = (P1000), setup = csv_state, teardown = drop_it)]
#[bench::quoted_1(args = (Q1), setup = csv_state, teardown = drop_it)]
#[bench::quoted_10(args = (Q10), setup = csv_state, teardown = drop_it)]
#[bench::quoted_100(args = (Q100), setup = csv_state, teardown = drop_it)]
#[bench::quoted_1000(args = (Q1000), setup = csv_state, teardown = drop_it)]
#[bench::escaped_1(args = (E1), setup = csv_state, teardown = drop_it)]
#[bench::escaped_10(args = (E10), setup = csv_state, teardown = drop_it)]
#[bench::escaped_100(args = (E100), setup = csv_state, teardown = drop_it)]
#[bench::escaped_1000(args = (E1000), setup = csv_state, teardown = drop_it)]
#[bench::interior_1(args = (I1), setup = csv_state, teardown = drop_it)]
#[bench::interior_10(args = (I10), setup = csv_state, teardown = drop_it)]
#[bench::interior_100(args = (I100), setup = csv_state, teardown = drop_it)]
#[bench::interior_1000(args = (I1000), setup = csv_state, teardown = drop_it)]
fn csv(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord) {
    let (mut reader, mut record, rows) = state;
    let mut total = 0_u64;
    while reader
        .read_byte_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    (black_box(check(total, rows)), reader, record)
}

suite!(SLICE, IO, PUSH, CSV);
