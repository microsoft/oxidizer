// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What the four dialect options beyond plain CSV actually cost.
//!
//! Four supported configurations are the ones a naive implementation routes
//! away from the SIMD kernel and onto the spans-based general machine: a
//! `RecordEnding::CrLf` dialect,
//! `Escape::Mysql`, any `Nulls` policy other than `None`, and a `Whitespace`
//! policy that exempts quoted fields. This suite is what puts a number on the
//! tradeoff each one makes.
//!
//! Each is handled on the vectorized path — the `CrLf` and NULL policies as
//! a pass over the finished record, the quote-exempting trim by recognizing
//! that the kernel never produces a quoted field, and `Escape::Mysql` by
//! declining only those records that actually contain a backslash. The suite
//! remains as the standing regression guard for that work.
//!
//! - `src/engine.rs` — `needs_general_parsing` and `needs_record_pass`
//!
//! # What is varied, and what is not
//!
//! Every case reads the same six-field records into a `ByteRecord` and asserts
//! the same checksum. `slice` alone is measured because the question is what
//! the parser core costs, not what a front end adds, and every front end shares
//! that core.
//!
//! The runtime-format dialect rows — `specialized` (the plain-CSV runtime
//! baseline) plus the `general_*` rows — all use `SliceReader::<Dynamic>` built
//! via `with_options`. That holds format dispatch constant across those six
//! rows, so only the dialect configuration varies. `specialized_static`
//! (`SliceReader::<Csv>`) and `csv` (the `csv` crate) are separate reference
//! rows measured in the same binary rather than runtime-format peers.
//!
//! The original rows contain no `\N`, empty field, padding, or backslash. They
//! isolate the tax of enabling each option when a record does not use it. The
//! `triggered` group complements them with one asserted 1,000-row corpus per
//! behavior: `MySQL` escapes, both NULL policies, trimming, CRLF, comments, and a
//! multi-byte delimiter. Keeping the groups separate prevents feature work
//! from being mistaken for option dispatch.
//!
//! `crlf` is the one case that cannot share the corpus, since a
//! `RecordEnding::CrLf` dialect will not accept a bare newline as a terminator.
//! It reads a `\r\n` corpus whose rows are therefore one byte wider, and its
//! number includes scanning that byte.
//!
//! The `general_` prefix on the case names marks the cases that ask for a
//! non-default dialect option.
//!
//! # Results
//!
//! These Callgrind measurements use Rust 1.100.1 on `x86_64` with AVX2 and BMI2.
//! Each marginal count is the difference between 100 and 1,000 rows, divided
//! by 900. The control disables only general-dialect SIMD eligibility.
//!
//! | Case | Control instructions/record | Optimized instructions/record |
//! |------|----------------------------:|------------------------------:|
//! | `specialized_static` | 706 | 706 |
//! | `specialized` | 728 | 724 |
//! | `csv` | 1,054 | 1,054 |
//! | `general_crlf` | 1,275 | 811 |
//! | `general_mysql_escape` | 1,217 | 797 |
//! | `general_nulls_mysql` | 1,396 | 871 |
//! | `general_nulls_postgres` | 1,391 | 868 |
//! | `general_trim_unquoted` | 1,425 | 895 |
//!
//! Every general option beats `csv` and stays below 1.25 times `specialized`.
//! NULL marking skips unchanged copies, and trimming starts at the first
//! padded field. A short backoff limits repeated probes on non-plain records.
//!
//! Triggered cases retain their checksums and NULL distinctions. Postgres NULL
//! handling falls from 761,677 to 627,837 instructions per 1,000 rows. Trimming
//! falls from 874,502 to 816,788, and CRLF falls from 1,277,678 to 814,244.
//! Dense MySQL escapes cost 1,711,188 against 1,666,848 in the control.
//! Dense MySQL NULLs cost 1,508,078 against 1,464,683.
//! Quoted trim fallback costs 1,206,809 against 1,193,372.
//! These 1.1-3.0% fallback costs accompany the 33-38% plain-input gains.
//!
//! Counts from separate benchmark binaries are not interchangeable. Inlining
//! decisions depend on the complete binary, so comparisons use identical
//! fixtures and separate clean builds of the control and optimized sources.
//!
//! # Linked cost of static formats
//!
//! A separate minimal consumer measured format selection without the benchmark
//! harness. It read `abc,def\n` (substituting tab or pipe for the comma) via
//! `next_line` and `record`, without headers, and summed field lengths. Every
//! format returned 600 and 6,000 for 100 and 1,000 rows. Runtime selection used
//! `black_box` on the format. Callgrind counted construction and the read loop;
//! subtracting the two runs and dividing by 900 gives instructions per row.
//!
//! Rust 1.97.1, `x86_64-unknown-linux-gnu`, `-C target-cpu=x86-64-v3`,
//! default features. Text is linked `.text` in bytes (`size -A`). The bench
//! profile uses fat LTO and one codegen unit. Three-format counts are in
//! CSV, TSV, pipe order.
//!
//! | Consumer | Release text | Instructions | Bench text | Instructions |
//! |---|---:|---:|---:|---:|
//! | Static CSV | 797075 | 205 | 764426 | 210 |
//! | Dynamic CSV | 855555 | 228 | 830682 | 229 |
//! | Static three | 858499 | 205/205/205 | 829210 | 210/210/210 |
//! | Dynamic three | 855571 | 228/226/228 | 831162 | 229/227/229 |
//!
//! `nm -SC` and `objdump -Cd` show three static scan bodies versus one
//! dynamic body. The static loops retain boundary and failure checks, with
//! slow materialization and parser errors out of line. Sharing more of the
//! loop would trade a consistent instruction saving for little or no linked
//! size reduction at three formats. `Engine`, `TypedMapping` and `Span` were
//! 760, 16 and 16 bytes, all aligned to 8 bytes in the release build with
//! debug information. These layouts are not API guarantees.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::io::Cursor;

use coseva::ByteRecord;
use coseva::config::{
    BlankRecords, Escape, FieldCount, FormatOptions, Headers, Limits, Nulls, ParseOptions, Quoting, RecordEnding, Whitespace,
};
use coseva::format::{Csv, Dynamic};
use coseva::stream::adapters::SliceReader;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const DIALECTS: &str = "dialects";
const TRIGGERED: &str = "triggered";
const POLICIES: &str = "policies";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this file needs a CRLF corpus of its own")]
mod fixture;

use fixture::{BUFFER, FIELD_BYTES, FIELDS, ROW_LEN, ROWS_100, ROWS_1000, drop_it};

static EXPECTED_FIELDS: [&[u8]; FIELDS] = [b"Boston", b"Massachusetts", b"4500000", b"42.3601", b"-71.0589", b"true"];

/// The shared row, terminated by `\r\n` instead of `\n`.
static CRLF_ROW: &[u8] = b"Boston,Massachusetts,4500000,42.3601,-71.0589,true\r\n";

const CRLF_LEN: usize = ROW_LEN + 1;

const fn crlf_corpus<const N: usize>() -> [u8; N] {
    let mut out = [0_u8; N];
    let mut index = 0;
    while index < N {
        out[index] = CRLF_ROW[index % CRLF_LEN];
        index += 1;
    }
    out
}

static CRLF_100: [u8; CRLF_LEN * 100] = crlf_corpus();
static CRLF_1000: [u8; CRLF_LEN * 1000] = crlf_corpus();

fn baseline(bytes: &'static [u8], rows: usize) -> State {
    state(bytes, rows, FormatOptions::CSV)
}

fn crlf(bytes: &'static [u8], rows: usize) -> State {
    state(bytes, rows, FormatOptions::CSV.record_ending(RecordEnding::CrLf))
}

fn mysql_escape(bytes: &'static [u8], rows: usize) -> State {
    state(bytes, rows, FormatOptions::CSV.escape(Escape::Mysql).quoting(Quoting::Never))
}

fn nulls_postgres(bytes: &'static [u8], rows: usize) -> State {
    state(bytes, rows, FormatOptions::CSV.nulls(Nulls::PostgresCsv))
}

fn nulls_mysql(bytes: &'static [u8], rows: usize) -> State {
    state(bytes, rows, FormatOptions::CSV.nulls(Nulls::Mysql))
}

fn trim_unquoted(bytes: &'static [u8], rows: usize) -> State {
    state(bytes, rows, FormatOptions::CSV.trim(Whitespace::FIELDS.unquoted_only()))
}

type State = (SliceReader<'static, Dynamic>, ByteRecord, usize);

fn assert_fields(record: &ByteRecord) {
    assert_eq!(record.len(), EXPECTED_FIELDS.len(), "wrong field count");
    for (index, expected) in EXPECTED_FIELDS.iter().enumerate() {
        assert_eq!(record.get(index), Some(*expected), "wrong field {index}");
    }
}

fn verify_dynamic_input(bytes: &'static [u8], rows: usize, format: FormatOptions) {
    assert_eq!(bytes.len() % rows, 0, "corpus rows must have equal width");
    let row_width = bytes.len() / rows;
    let row = &bytes[..row_width];
    let mut parser = SliceReader::<Dynamic>::with_options(row, format, ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER))
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut record = ByteRecord::with_capacity(FIELDS, CRLF_LEN);
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark oracle failed: {error}"))
        .expect("benchmark oracle stopped before its row");
    line.read_byte_record_into(&mut record)
        .unwrap_or_else(|error| panic!("benchmark oracle failed: {error}"));
    assert_fields(&record);
    assert_eq!(record.index(), 0, "wrong record index");
    assert_eq!(record.byte_range(), 0..row_width, "wrong record boundary");
    assert!(
        parser
            .next_line()
            .unwrap_or_else(|error| panic!("benchmark oracle failed at EOF: {error}"))
            .is_none(),
        "benchmark oracle parsed extra records"
    );
}

fn verify_static_input(bytes: &'static [u8], rows: usize) {
    assert_eq!(bytes.len() % rows, 0, "corpus rows must have equal width");
    let row_width = bytes.len() / rows;
    let mut parser = SliceReader::<Csv>::new(
        &bytes[..row_width],
        ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER),
    )
    .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut record = ByteRecord::with_capacity(FIELDS, CRLF_LEN);
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark oracle failed: {error}"))
        .expect("benchmark oracle stopped before its row");
    line.read_byte_record_into(&mut record)
        .unwrap_or_else(|error| panic!("benchmark oracle failed: {error}"));
    assert_fields(&record);
    assert_eq!(record.index(), 0, "wrong record index");
    assert_eq!(record.byte_range(), 0..row_width, "wrong record boundary");
    assert!(
        parser
            .next_line()
            .unwrap_or_else(|error| panic!("benchmark oracle failed at EOF: {error}"))
            .is_none(),
        "benchmark oracle parsed extra records"
    );
}

fn state(bytes: &'static [u8], rows: usize, format: FormatOptions) -> State {
    verify_dynamic_input(bytes, rows, format);
    let parser = SliceReader::<Dynamic>::with_options(bytes, format, ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER))
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(FIELDS, CRLF_LEN), rows)
}

/// Assert the case saw every field of every record.
///
/// Every configuration yields identical fields over these corpora, so one
/// expectation covers them all and a case whose dialect changed what it parsed
/// would fail rather than report a different number.
fn check(total: u64, rows: usize) -> u64 {
    let expected = rows as u64 * FIELD_BYTES;
    assert_eq!(total, expected, "benchmark parsed the wrong fields");
    total
}

type StaticState = (SliceReader<'static, Csv>, ByteRecord, usize);
type CsvState = (::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, usize);

fn static_state(bytes: &'static [u8], rows: usize) -> StaticState {
    verify_static_input(bytes, rows);
    let parser = SliceReader::<Csv>::new(bytes, ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER))
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(FIELDS, CRLF_LEN), rows)
}

// The generated benchmark module below takes the `csv` name, so the crate
// itself is reached through an absolute path everywhere in this file.
fn csv_state(bytes: &'static [u8], rows: usize) -> CsvState {
    assert_eq!(bytes.len() % rows, 0, "corpus rows must have equal width");
    let row_width = bytes.len() / rows;
    let mut oracle = ::csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(&bytes[..row_width]));
    let mut oracle_record = ::csv::ByteRecord::with_capacity(CRLF_LEN, FIELDS);
    assert!(
        oracle
            .read_byte_record(&mut oracle_record)
            .unwrap_or_else(|error| panic!("benchmark oracle failed: {error}")),
        "benchmark oracle stopped before its row"
    );
    assert_eq!(oracle_record.len(), EXPECTED_FIELDS.len(), "wrong field count");
    for (index, expected) in EXPECTED_FIELDS.iter().enumerate() {
        assert_eq!(oracle_record.get(index), Some(*expected), "wrong field {index}");
    }
    assert!(
        !oracle
            .read_byte_record(&mut oracle_record)
            .unwrap_or_else(|error| panic!("benchmark oracle failed at EOF: {error}")),
        "benchmark oracle parsed extra records"
    );

    let reader = ::csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(bytes));
    (reader, ::csv::ByteRecord::with_capacity(CRLF_LEN, FIELDS), rows)
}

fn sum(record: &ByteRecord) -> u64 {
    let mut total = 0_u64;
    for index in 0..record.len() {
        total = total.wrapping_add(record.get(index).map_or(0, <[u8]>::len) as u64);
    }
    total
}

fn run(state: State) -> (u64, SliceReader<'static, Dynamic>, ByteRecord) {
    let (mut parser, mut record, rows) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, rows)), parser, record)
}

macro_rules! dialect_case {
    (
        $identity:ident,
        $name:ident,
        $label:literal,
        $build:ident,
        $c100:expr,
        $c1000:expr
    ) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($identity, DIALECTS, $label)]
        #[bench::rows_100(args = ($c100, 100), setup = self::$build, teardown = drop_it)]
        #[bench::rows_1000(args = ($c1000, 1000), setup = self::$build, teardown = drop_it)]
        fn $name(state: State) -> (u64, SliceReader<'static, Dynamic>, ByteRecord) {
            run(state)
        }
    };
}

dialect_case!(SPECIALIZED, specialized, "specialized", baseline, ROWS_100, ROWS_1000);
dialect_case!(GENERAL_CRLF, general_crlf, "general_crlf", crlf, &CRLF_100, &CRLF_1000);
dialect_case!(
    GENERAL_MYSQL_ESCAPE,
    general_mysql_escape,
    "general_mysql_escape",
    mysql_escape,
    ROWS_100,
    ROWS_1000
);

const TRIGGER_ROWS: usize = 1000;

const fn repeated<const N: usize>(row: &[u8]) -> [u8; N] {
    let mut out = [0_u8; N];
    let mut index = 0;
    while index < N {
        out[index] = row[index % row.len()];
        index += 1;
    }
    out
}

static MYSQL_ESCAPE: [u8; 11 * TRIGGER_ROWS] = repeated(b"one\\ttwo,x\n");
static NULL_POSTGRES: [u8; 8 * TRIGGER_ROWS] = repeated(b",value,\n");
static NULL_MYSQL: [u8; 9 * TRIGGER_ROWS] = repeated(b"\\N,value\n");
static TRIMMED: [u8; 14 * TRIGGER_ROWS] = repeated(b"  one  , two \n");
/// A quoted field alongside a padded unquoted field.
///
/// `Whitespace::unquoted_only` cannot stay on the vectorized path for this
/// corpus because only the general parser knows which field was quoted while it
/// trims. Measured against `trim_quoted_control`, which reads the same bytes
/// under a dialect that asks for no trimming.
static TRIM_QUOTED: [u8; 14 * TRIGGER_ROWS] = repeated(b"\"one\",  two  \n");
static COMMENTED: [u8; 19 * TRIGGER_ROWS] = repeated(b"# ignored\none,two\n\n");
static MULTIBYTE: [u8; 13 * TRIGGER_ROWS] = repeated(b"one||two|||x\n");

type TriggerInput = (&'static [u8], FormatOptions, u64, &'static [bool]);
type TriggerState = (SliceReader<'static, Dynamic>, ByteRecord, u64);

fn verify_trigger_nulls(bytes: &'static [u8], format: FormatOptions, expected_nulls: &[bool]) {
    if expected_nulls.is_empty() {
        return;
    }
    assert_eq!(bytes.len() % TRIGGER_ROWS, 0, "triggered corpus rows must have equal width");
    let row_width = bytes.len() / TRIGGER_ROWS;
    let mut oracle = SliceReader::<Dynamic>::with_options(
        &bytes[..row_width],
        format,
        ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER),
    )
    .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut record = ByteRecord::with_capacity(FIELDS, CRLF_LEN);
    let mut line = oracle
        .next_line()
        .unwrap_or_else(|error| panic!("triggered oracle failed: {error}"))
        .expect("triggered oracle stopped before its row");
    line.read_byte_record_into(&mut record)
        .unwrap_or_else(|error| panic!("triggered oracle failed: {error}"));
    assert_eq!(record.len(), expected_nulls.len(), "wrong triggered NULL field count");
    for (index, &expected_null) in expected_nulls.iter().enumerate() {
        assert_eq!(record.is_null(index), Some(expected_null), "wrong NULL flag at field {index}");
    }
    assert!(
        oracle
            .next_line()
            .unwrap_or_else(|error| panic!("triggered oracle failed at EOF: {error}"))
            .is_none(),
        "triggered oracle parsed extra records"
    );
}

fn trigger_state(input: TriggerInput) -> TriggerState {
    let (bytes, format, expected, expected_nulls) = input;
    verify_trigger_nulls(bytes, format, expected_nulls);
    let parser = SliceReader::<Dynamic>::with_options(bytes, format, ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER))
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(FIELDS, CRLF_LEN), expected)
}

fn run_triggered(state: TriggerState) -> (u64, SliceReader<'static, Dynamic>, ByteRecord) {
    let (mut parser, mut record, expected) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    assert_eq!(total, expected, "benchmark parsed the wrong fields");
    (black_box(total), parser, record)
}

// rustfmt re-indents multi-line attributes in this body further on every run.
#[rustfmt::skip]
macro_rules! triggered_case {
    ($identity:ident, $name:ident, $label:literal, $bytes:expr, $format:expr, $expected:expr, $nulls:expr) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($identity, TRIGGERED, $label)]
        #[bench::rows_1000(
            args = (($bytes, $format, $expected, $nulls)),
            setup = trigger_state,
            teardown = drop_it
        )]
        fn $name(state: TriggerState) -> (u64, SliceReader<'static, Dynamic>, ByteRecord) {
            run_triggered(state)
        }
    };
}

triggered_case!(
    MYSQL_ESCAPE_TRIGGERED,
    mysql_escape_triggered,
    "mysql_escape_triggered",
    &MYSQL_ESCAPE,
    FormatOptions::CSV.escape(Escape::Mysql).quoting(Quoting::Never),
    (8 * TRIGGER_ROWS) as u64,
    &[]
);
triggered_case!(
    NULL_POSTGRES_TRIGGERED,
    null_postgres_triggered,
    "null_postgres_triggered",
    &NULL_POSTGRES,
    FormatOptions::CSV.nulls(Nulls::PostgresCsv),
    (5 * TRIGGER_ROWS) as u64,
    &[true, false, true]
);
triggered_case!(
    NULL_MYSQL_TRIGGERED,
    null_mysql_triggered,
    "null_mysql_triggered",
    &NULL_MYSQL,
    FormatOptions::CSV.escape(Escape::Mysql).quoting(Quoting::Never).nulls(Nulls::Mysql),
    (5 * TRIGGER_ROWS) as u64,
    &[true, false]
);
triggered_case!(
    TRIM_TRIGGERED,
    trim_triggered,
    "trim_triggered",
    &TRIMMED,
    FormatOptions::CSV.trim(Whitespace::FIELDS.unquoted_only()),
    (6 * TRIGGER_ROWS) as u64,
    &[]
);
triggered_case!(
    TRIM_QUOTED_FALLBACK,
    trim_quoted_fallback,
    "trim_quoted_fallback",
    &TRIM_QUOTED,
    FormatOptions::CSV.trim(Whitespace::FIELDS.unquoted_only()),
    (6 * TRIGGER_ROWS) as u64,
    &[]
);
triggered_case!(
    TRIM_QUOTED_CONTROL,
    trim_quoted_control,
    "trim_quoted_control",
    &TRIM_QUOTED,
    FormatOptions::CSV,
    (10 * TRIGGER_ROWS) as u64,
    &[]
);
triggered_case!(
    CRLF_TRIGGERED,
    crlf_triggered,
    "crlf_triggered",
    &CRLF_1000,
    FormatOptions::CSV.record_ending(RecordEnding::CrLf),
    FIELD_BYTES * TRIGGER_ROWS as u64,
    &[]
);
triggered_case!(
    COMMENTS_TRIGGERED,
    comments_triggered,
    "comments_triggered",
    &COMMENTED,
    FormatOptions::CSV.comment(Some(b'#')).blank_records(BlankRecords::Skip),
    (6 * TRIGGER_ROWS) as u64,
    &[]
);
triggered_case!(
    MULTIBYTE_TRIGGERED,
    multibyte_triggered,
    "multibyte_triggered",
    &MULTIBYTE,
    FormatOptions::CSV.delimiter_sequence(b"||"),
    (8 * TRIGGER_ROWS) as u64,
    &[]
);
dialect_case!(
    GENERAL_NULLS_POSTGRES,
    general_nulls_postgres,
    "general_nulls_postgres",
    nulls_postgres,
    ROWS_100,
    ROWS_1000
);
dialect_case!(
    GENERAL_NULLS_MYSQL,
    general_nulls_mysql,
    "general_nulls_mysql",
    nulls_mysql,
    ROWS_100,
    ROWS_1000
);
dialect_case!(
    GENERAL_TRIM_UNQUOTED,
    general_trim_unquoted,
    "general_trim_unquoted",
    trim_unquoted,
    ROWS_100,
    ROWS_1000
);

// The same bytes through the format-specialized parser the other suites use,
// which is what a caller gets when the format is known at compile time.
#[apply(benchmark!)]
#[metabench::benchmark(SPECIALIZED_STATIC, DIALECTS, "specialized_static")]
#[bench::rows_100(args = (ROWS_100, 100), setup = static_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000, 1000), setup = static_state, teardown = drop_it)]
fn specialized_static(state: StaticState) -> (u64, SliceReader<'static, Csv>, ByteRecord) {
    let (mut parser, mut record, rows) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, rows)), parser, record)
}

// The `csv` crate over the same bytes, so the general-path rows can be read
// against something outside this crate rather than only against each other.
#[apply(benchmark!)]
#[metabench::benchmark(CSV, DIALECTS, "csv")]
#[bench::rows_100(args = (ROWS_100, 100), setup = csv_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000, 1000), setup = csv_state, teardown = drop_it)]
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

#[derive(Clone, Copy)]
enum Policy {
    Baseline,
    ExactFields,
    MatchFirstFields,
    BlankSkip,
    CustomLimits,
}

fn policy_state(kind: Policy, rows: usize) -> State {
    let bytes = if rows == 100 { ROWS_100 } else { ROWS_1000 };
    let mut format = FormatOptions::CSV;
    let mut options = ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER);
    match kind {
        Policy::Baseline => {}
        Policy::ExactFields => options = options.field_count(FieldCount::Exact(FIELDS)),
        Policy::MatchFirstFields => options = options.field_count(FieldCount::MatchFirst),
        Policy::BlankSkip => format = format.blank_records(BlankRecords::Skip),
        Policy::CustomLimits => options = options.limits(Limits::new(ROW_LEN, 13, FIELDS)),
    }
    let parser = SliceReader::with_options(bytes, format, options).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(FIELDS, CRLF_LEN), rows)
}

fn run_policy(state: State) -> (u64, SliceReader<'static, Dynamic>, ByteRecord) {
    let (mut parser, mut record, rows) = state;
    let (mut total, mut seen) = (0_u64, 0);
    while let Some(mut line) = parser.next_line().expect("policy benchmark line") {
        line.read_byte_record_into(&mut record).expect("policy benchmark record");
        assert_eq!(record.len(), FIELDS, "wrong policy field count");
        total = total.wrapping_add(sum(&record));
        seen += 1;
    }
    assert_eq!(seen, rows, "wrong policy record count");
    (black_box(check(total, rows)), parser, record)
}

macro_rules! policy_case {
    ($id:ident, $function:ident, $label:literal, $kind:expr) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($id, POLICIES, $label)]
        #[bench::rows_100(args = ($kind, 100), setup = self::policy_state, teardown = drop_it)]
        #[bench::rows_1000(args = ($kind, 1000), setup = self::policy_state, teardown = drop_it)]
        fn $function(state: State) -> (u64, SliceReader<'static, Dynamic>, ByteRecord) {
            run_policy(state)
        }
    };
}

policy_case!(POLICY_BASELINE, policy_baseline, "baseline", Policy::Baseline);
policy_case!(EXACT_FIELDS, policy_exact_fields, "exact_fields", Policy::ExactFields);
policy_case!(
    MATCH_FIRST_FIELDS,
    policy_match_first_fields,
    "match_first_fields",
    Policy::MatchFirstFields
);
policy_case!(BLANK_SKIP, policy_blank_skip, "blank_skip", Policy::BlankSkip);
policy_case!(CUSTOM_LIMITS, policy_custom_limits, "custom_limits", Policy::CustomLimits);

static WITH_BLANKS: [u8; (ROW_LEN + 3) * TRIGGER_ROWS] = repeated(b"\n\r\nBoston,Massachusetts,4500000,42.3601,-71.0589,true\n");

fn blank_triggered_state() -> State {
    let parser = SliceReader::with_options(
        &WITH_BLANKS,
        FormatOptions::CSV.blank_records(BlankRecords::Skip),
        ParseOptions::new().headers(Headers::None),
    )
    .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(FIELDS, CRLF_LEN), TRIGGER_ROWS)
}

#[apply(benchmark!)]
#[metabench::benchmark(
    BLANK_SKIP_TRIGGERED, POLICIES, "blank_skip_triggered",
    gungraun_setup = blank_triggered_state, gungraun_teardown = drop_it
)]
fn policy_blank_skip_triggered(state: State) -> (u64, SliceReader<'static, Dynamic>, ByteRecord) {
    run_policy(state)
}

suite!(
    POLICY_BASELINE,
    EXACT_FIELDS,
    MATCH_FIRST_FIELDS,
    BLANK_SKIP,
    CUSTOM_LIMITS,
    BLANK_SKIP_TRIGGERED,
    SPECIALIZED,
    GENERAL_CRLF,
    GENERAL_MYSQL_ESCAPE,
    GENERAL_NULLS_POSTGRES,
    GENERAL_NULLS_MYSQL,
    GENERAL_TRIM_UNQUOTED,
    SPECIALIZED_STATIC,
    CSV,
    MYSQL_ESCAPE_TRIGGERED,
    NULL_POSTGRES_TRIGGERED,
    NULL_MYSQL_TRIGGERED,
    TRIM_TRIGGERED,
    TRIM_QUOTED_FALLBACK,
    TRIM_QUOTED_CONTROL,
    CRLF_TRIGGERED,
    COMMENTS_TRIGGERED,
    MULTIBYTE_TRIGGERED,
);
