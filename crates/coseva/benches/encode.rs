// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What it costs to write a record, across the three emitters and against the
//! `csv` writer.
//!
//! Every other suite in this directory reads. This one covers `emit.rs`, the
//! three emitters and the `CsvEncode` derive, so a regression on the write
//! path shows up here.
//!
//! # The corpus
//!
//! The same six fields the read suites parse, taken apart into the slices that
//! produced them, so a row written here is byte-for-byte the row read there.
//! Each group verifies its output according to its fixture:
//!
//! - Retained-output slice cases (`vec`, `io`, `vec_slices`, `csv_writer`)
//!   verify exact corpus bytes in untimed teardown.
//! - Streamed push cases (`push`, `push_record`) sum chunk lengths without
//!   retaining output bytes, verifying total length only.
//! - Full-row typed cases (`vec_encode`, `vec_serialize`, `csv_serialize`, and
//!   their runtime-format and one-call twins) verify the row count in untimed
//!   teardown because `f64` formatting can legitimately differ in spelling from
//!   the read corpus text.
//! - Narrow and wide string-only staging cases (`*_direct`, `*_encode`,
//!   `*_serialize`, `*_builder`) verify exact expected bytes and row counts in
//!   fixture-specific untimed teardowns.
//! - Activated policy and scripted-sink cases verify exact expected bytes for
//!   their own fixtures.
//!
//! The main `encode` group runs 1, 10, 100, and 1,000 rows: 1 row exposes
//! fixed startup cost, and the 10/100/1,000 progression confirms linearity (and
//! tracks buffer-flush scaling in `io`). Marginal per-record figures take the
//! difference between 100 and 1,000 rows. The `staging` group runs the 100- and
//! 1,000-row marginal pair.
//!
//! # The cases
//!
//! `vec`, `io`, and `push` write six borrowed slices through `BytesWriter`,
//! `IoWriter`, and `RecordWriter`, against `csv_writer` doing the same through
//! `csv::Writer`. The sinks are all in memory, so no case measures the
//! operating system.
//!
//! `vec_encode` writes the same row from a struct through `#[derive(CsvEncode)]`
//! and `vec_serialize` writes it through Serde, against `csv_serialize`. Read
//! against each other these say what native encoding saves, which is the same
//! question `decode` and `deserialize` ask of the read path.
//!
//! `vec_encode_dynamic` and `vec_serialize_dynamic` write the same struct rows
//! through a `BytesWriter<Dynamic>` holding `FormatOptions::CSV`. Read against
//! `vec_encode` and `vec_serialize` they say what a runtime format costs.
//!
//! # Profiles and results
//!
//! The workspace `bench` profile builds with fat LTO (`Cargo.toml`). The tables
//! below are historical Callgrind instruction counts; "Per record" is the
//! marginal cost `(rows_1000 - rows_100) / 900` so one-time setup falls out.
//!
//! Unquoted emission retains its scalar loop: a word-based bulk-copy prototype
//! (kept in `benches/needs_quotes.rs` for reproducibility, not in production)
//! improved isolated long-field microbenchmarks but regressed short-record
//! end-to-end `escape_unquoted` counts.
//!
//! Historical tuning note (clean `x86_64` Rust 1.100.1 trial builds, separate
//! from the baseline tables below): direct scalar Serde emission and
//! compile-time headerless specialization lowered `vec_serialize` from 1,966 to
//! 1,724 Ir/record, `serialize_to_vec` from 1,980 to 1,739, and
//! `wide_serialize` from 1,784 to 1,545 while leaving `narrow_serialize` (453)
//! and `vec_encode` (1,592) unchanged. Earlier rejected trials from that same
//! tuning pass (fixed 8/4/2/1-byte copies, a separate static CSV append parser,
//! first-record output reservations, extra `EncodeField` inlining, and the
//! unquoted bulk-copy loop) are not retained because each regressed either
//! fat-LTO or dependent-build instruction counts.
//!
//! Writing borrowed slices:
//!
//! | Case         | 1     | 10     | 100     | 1000      | Per record | vs `csv` |
//! |--------------|-------|--------|---------|-----------|------------|----------|
//! | `vec`        |   801 |  6,165 |  59,805 |   596,205 |        596 | -50%     |
//! | `push`       | 1,004 |  7,073 |  61,823 |   603,267 |        602 | -49%     |
//! | `io`         | 1,058 |  5,371 |  48,283 |   523,037 |        528 | -56%     |
//! | `csv_writer` | 1,570 | 12,300 | 119,382 | 1,190,920 |      1,191 |          |
//!
//! Writing a struct:
//!
//! | Case             | 1     | 10     | 100     | 1000      | Per record | vs `csv` |
//! |------------------|-------|--------|---------|-----------|------------|----------|
//! | `vec_encode`     | 1,496 | 13,151 | 129,701 | 1,295,201 |      1,295 | -40%     |
//! | `vec_serialize`  | 1,724 | 15,548 | 153,788 | 1,536,188 |      1,536 | -29%     |
//! | `csv_serialize`  | 2,552 | 22,156 | 217,978 | 2,176,910 |      2,177 |          |
//!
//! Writing a struct under a runtime format:
//!
//! | Case                    | 100     | 1000      | Per record | vs static |
//! |-------------------------|---------|-----------|------------|-----------|
//! | `vec_encode_dynamic`    | 186,401 | 1,862,201 |      1,862 | +43.8%    |
//! | `vec_serialize_dynamic` | 199,488 | 1,993,188 |      1,993 | +29.8%    |
//!
//! # Writing slices
//!
//! The direct vector and push paths cost 596 and 602 instructions per record.
//! Against the `csv` writer's 1,191, they save 50% and 49%. The buffered I/O
//! path is lower at 528 over the final range because that range amortizes its
//! internal buffer flushes differently; it is not a direct-vector baseline.
//!
//! `vec` is exactly linear: 596.0 instructions per record between 10 and 100
//! rows and 596.0 between 100 and 1000. `io` is not. It costs about 477 per
//! record over the middle range and 528 over the final one, and flushing its
//! 8 KiB buffer into the sink is the only work it does that scales differently
//! from the others. This suite does not isolate that, so `io`'s marginal cost
//! is best read as rising with the number of flushes rather than as a fixed
//! 528.
//!
//! # Writing a struct is mostly not a CSV question
//!
//! The typed cases cost more than the slice cases and still save 40% (the
//! derive) and 29% (Serde) against `csv`.
//!
//! The slice cases copy text that is already text. The typed cases first render
//! two `f64` and a `u32` from their binary forms, and float formatting is
//! expensive on any path. Both sides pay it: `csv_serialize` costs 2,177
//! against `csv_writer`'s 1,191, a 1.83-fold rise, and `vec_encode` costs 1,295
//! against `vec`'s 596, a 2.17-fold rise. So the comparison stays fair, but a
//! large part of what it compares is number formatting rather than CSV.
//!
//! All three typed cases are effectively linear: 1,295.0, 1,536.0 and 2,175.8
//! instructions per record between 10 and 100 rows, and 1,295.0, 1,536.0 and
//! 2,176.6 between 100 and 1000. The per-record figures are therefore stable,
//! even though they mix formatting and framing.
//!
//! This suite does not separate the two. The `staging` group below writes
//! string fields only, which keeps float formatting out of the typed paths.
//!
//! # The derive against Serde
//!
//! `vec_encode` beats `vec_serialize` by 15.7%. On the read path the same
//! comparison is worth more: `benches/decode.rs` records 657 instructions per
//! record for its native slice case against 904 for Serde, a 27% saving.
//!
//! A likely reason, from reading the two paths rather than from a measurement
//! here, is what Serde has to do in each direction. Reading through Serde
//! drives a `Deserializer` that visits fields by name and works out where each
//! one is, while the derive resolves that mapping once and indexes directly.
//! Writing has no such lookup on either side, because fields come out in
//! declaration order. The derive's advantage is then mostly the `Serializer`
//! dispatch it skips, and the shared formatting cost dilutes that.
//!
//! # A runtime format
//!
//! `Dynamic` holding `FormatOptions::CSV` writes the same bytes as the static
//! `Csv` format, but it costs 43.8% more per record through the derive and
//! 29.8% more through Serde. The static format folds the CSV quoting policy
//! into the caller at compile time. Under `Dynamic` the quoting policy and the
//! dialect are matched for every field, and the field writer and its quote
//! scan (`write_record_field` and `needs_csv_quotes`) stay out of line. Those
//! two calls account for most of the difference. Float formatting is the same
//! on both paths.
//!
//! The one-call entry points `encode_to_vec` and `serialize_to_vec` also take
//! `FormatOptions::CSV`, but they choose a static emitter from it once, and
//! cost about the same per record as the static rows.
//!
//! # What this does not measure
//!
//! The first `encode` group remains an unquoted baseline. The `activated`
//! group below isolates every quoting and escaping policy on fields that make
//! it fire, and compares direct, native-derived and Serde emission over
//! byte-identical asserted output.
//!
//! Writing to a file. `io` writes to a `Vec<u8>`, so its numbers are the
//! emitter's own cost and not the cost of a syscall.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::cell::Cell;
use std::hint::black_box;
use std::io::{self, Cursor, Write};
use std::num::NonZeroUsize;
use std::sync::LazyLock;

use bytesbuf::BytesView;
use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, Escape, FormatOptions, Nulls, Quoting};
use coseva::encode_to_writer;
use coseva::encoding::CsvEncode;
use coseva::format::{Csv, Dynamic};
use coseva::stream::RecordWriter;
use coseva::stream::adapters::{BytesWriter, IoWriter};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const ENCODE: &str = "encode";
const STAGING: &str = "staging";
const ACTIVATED_GROUP: &str = "activated";
const SINK_BACKED: &str = "sink_backed";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this file writes the corpus rather than reading it")]
mod fixture;

use fixture::{BUFFER, ROW, ROW_LEN, drop_it};

// The rows below are statics, so every measured body reads them through
// `black_box`. Once the encoder inlines into a body, the compiler can otherwise
// decide quoting for a static row at build time and measure nothing.

/// The six fields of the read suites' row, as the slices that built it.
static FIELDS: [&[u8]; 6] = [b"Boston", b"Massachusetts", b"4500000", b"42.3601", b"-71.0589", b"true"];

/// The same row as a struct, for the derive and Serde cases.
#[derive(Clone, CsvEncode, ::serde::Serialize)]
#[expect(clippy::struct_field_names, reason = "the field names are the corpus's header names")]
struct City {
    city: &'static str,
    state: &'static str,
    population: u32,
    latitude: f64,
    longitude: f64,
    coastal: bool,
}

static CITY: City = City {
    city: "Boston",
    state: "Massachusetts",
    population: 4_500_000,
    latitude: 42.3601,
    longitude: -71.0589,
    coastal: true,
};

/// A narrow row of two string fields, for the staging measurement.
///
/// String fields keep the case measuring what typed emission itself costs:
/// framing a field and, before direct typed emission, staging it in a
/// `ByteRecord`, rather than the `core::fmt` rendering of a float, which every
/// path pays equally.
static NARROW_FIELDS: [&[u8]; 2] = [b"Boston", b"Massachusetts"];

/// Exact encoded bytes for one [`NARROW_FIELDS`] row.
const NARROW_ROW: &[u8] = b"Boston,Massachusetts\n";

/// A wide row of twelve string fields, for the same measurement at width.
///
/// Staging copies every field once, so its cost grows with the field count;
/// a wide row is where an intermediate copy would show up most.
static WIDE_FIELDS: [&[u8]; 12] = [
    b"Boston",
    b"Massachusetts",
    b"Suffolk",
    b"United States",
    b"North America",
    b"Eastern",
    b"coastal",
    b"harbor",
    b"colonial",
    b"seaport",
    b"historic",
    b"walkable",
];

/// Exact encoded bytes for one [`WIDE_FIELDS`] row.
const WIDE_ROW: &[u8] =
    b"Boston,Massachusetts,Suffolk,United States,North America,Eastern,coastal,harbor,colonial,seaport,historic,walkable\n";

/// The narrow row as a struct, for the derive and Serde cases.
#[derive(Clone, CsvEncode, ::serde::Serialize)]
struct Narrow {
    city: &'static str,
    state: &'static str,
}

static NARROW: Narrow = Narrow {
    city: "Boston",
    state: "Massachusetts",
};

/// The wide row as a struct, its fields in the same order as [`WIDE_FIELDS`].
#[derive(Clone, CsvEncode, ::serde::Serialize)]
struct Wide {
    city: &'static str,
    state: &'static str,
    county: &'static str,
    country: &'static str,
    continent: &'static str,
    timezone: &'static str,
    terrain: &'static str,
    feature: &'static str,
    era: &'static str,
    kind: &'static str,
    note: &'static str,
    trait_: &'static str,
}

static WIDE: Wide = Wide {
    city: "Boston",
    state: "Massachusetts",
    county: "Suffolk",
    country: "United States",
    continent: "North America",
    timezone: "Eastern",
    terrain: "coastal",
    feature: "harbor",
    era: "colonial",
    kind: "seaport",
    note: "historic",
    trait_: "walkable",
};

/// String-only typed row whose contents force both quoting and quote escaping.
#[derive(Clone, CsvEncode, ::serde::Serialize)]
struct Activated {
    left: &'static str,
    right: &'static str,
}

static ACTIVATED: Activated = Activated {
    left: "a,b",
    right: "say \"hi\"",
};

/// Calculate the encoded length of an unquoted fixture row.
///
/// Sums the raw lengths of `fields` and adds one byte per field for the
/// separating delimiters and terminating newline. This computes the fixture's
/// expected framing length rather than observing an emitter's actual output.
fn corpus_len(fields: &[&[u8]]) -> usize {
    fields.iter().map(|field| field.len()).sum::<usize>() + fields.len()
}

fn memory() -> &'static GlobalPool {
    static POOL: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);
    &POOL
}

fn append_view(output: &mut Vec<u8>, mut view: BytesView) {
    while !view.is_empty() {
        let slice = view.first_slice();
        let len = slice.len();
        output.extend_from_slice(slice);
        view.advance(len);
    }
}

/// Write repeated fixture rows with the field-at-a-time builder.
///
/// Writes `rows` copies of `fields` through `begin_record`/`write_field`/`finish`
/// and returns `rows * corpus_len(fields)` as the fixture's expected length.
/// Exact output verification runs in the untimed teardown on the finished buffer.
fn build_rows(emitter: &mut BytesWriter<'_, Csv>, rows: usize, fields: &[&[u8]]) -> usize {
    for _ in 0..rows {
        let mut pending = emitter
            .begin_record()
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
        for field in fields {
            pending
                .write_field(field)
                .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
        }
        pending.finish().unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    rows * corpus_len(fields)
}

fn options() -> EmitOptions {
    EmitOptions::new()
        .headers(coseva::config::WriteHeaders::None)
        .output_chunk_size(NonZeroUsize::new(BUFFER).expect("nonzero"))
}

/// Assert the total written byte length matches `rows * ROW_LEN`.
///
/// For streamed push cases that do not retain output bytes, this is a length-only
/// guard. Retained-output slice cases pair it with exact byte verification in
/// [`check_corpus_bytes`].
fn check(written: usize, rows: usize) -> usize {
    assert_eq!(written, rows * ROW_LEN, "benchmark wrote the wrong byte length");
    written
}

/// Untimed teardown that verifies every emitted row matches `expected_row` byte
/// for byte.
fn check_exact_rows(output: &[u8], rows: usize, expected_row: &[u8]) {
    assert_eq!(output.len(), rows * expected_row.len(), "benchmark wrote the wrong byte length");
    for row in output.chunks_exact(expected_row.len()) {
        assert_eq!(row, expected_row, "benchmark wrote different CSV bytes");
    }
}

/// Untimed teardown for retained-output slice cases over the main read corpus.
fn check_corpus_bytes((output, rows): (Vec<u8>, usize)) {
    check_exact_rows(&output, rows, ROW);
}

/// Untimed teardown for narrow staging cases (direct, native, Serde, builder).
fn check_narrow_rows((output, rows): (Vec<u8>, usize)) {
    check_exact_rows(&output, rows, NARROW_ROW);
}

/// Untimed teardown for wide staging cases (direct, native, Serde, builder).
fn check_wide_rows((output, rows): (Vec<u8>, usize)) {
    check_exact_rows(&output, rows, WIDE_ROW);
}

/// Untimed teardown for full-row typed cases (`City`) that checks the row count.
///
/// Full-row typed cases render `f64` values through binary-to-decimal
/// formatting, which may legitimately spell floats differently from the read
/// corpus text, so this checks the newline-delimited row count outside the
/// timed region.
#[expect(
    clippy::naive_bytecount,
    reason = "this runs outside the measured region, where a dependency would not earn itself"
)]
fn check_row_count((output, rows): (Vec<u8>, usize)) {
    let count = output.iter().filter(|&&byte| byte == b'\n').count();
    assert_eq!(count, rows, "benchmark wrote the wrong number of rows");
}

/// A sink large enough for the widest corpus, so no case grows one while being
/// measured.
fn sink() -> Vec<u8> {
    Vec::with_capacity(ROW_LEN * 1000 + 1024)
}

type VecState = (BytesWriter<'static, Csv>, usize);
type IoState = (IoWriter<'static, Vec<u8>, Csv>, usize);
type PushState = (RecordWriter<'static, Csv>, usize);
type CsvState = (::csv::Writer<Vec<u8>>, usize);

fn vec_state(rows: usize) -> VecState {
    let emitter = BytesWriter::<Csv>::new(options(), memory()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (emitter, rows)
}

/// [`vec_state`] for the wide corpus.
fn wide_vec_state(rows: usize) -> VecState {
    vec_state(rows)
}

fn io_state(rows: usize) -> IoState {
    let emitter = IoWriter::<_, Csv>::new(sink(), options(), memory()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (emitter, rows)
}

fn push_state(rows: usize) -> PushState {
    let emitter = RecordWriter::<Csv>::new(options(), memory()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (emitter, rows)
}

// The generated benchmark module below takes the `csv` name, so the crate
// itself is reached through an absolute path everywhere in this file.
fn csv_state(rows: usize) -> CsvState {
    let writer = ::csv::WriterBuilder::new()
        .has_headers(false)
        .buffer_capacity(BUFFER)
        .from_writer(sink());
    (writer, rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(VEC, ENCODE, "vec")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_corpus_bytes)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_corpus_bytes)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_corpus_bytes)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_corpus_bytes)]
fn vec(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_slices(black_box(&FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    check(output.len(), rows);
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO, ENCODE, "io")]
#[bench::rows_1(args = (1), setup = io_state, teardown = check_corpus_bytes)]
#[bench::rows_10(args = (10), setup = io_state, teardown = check_corpus_bytes)]
#[bench::rows_100(args = (100), setup = io_state, teardown = check_corpus_bytes)]
#[bench::rows_1000(args = (1000), setup = io_state, teardown = check_corpus_bytes)]
fn io(state: IoState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push(black_box(FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    emitter.finish().unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    let output = emitter.into_inner().unwrap_or_else(|_| panic!("benchmark writer did not finish"));
    check(output.len(), rows);
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(VEC_SLICES, ENCODE, "vec_slices")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_corpus_bytes)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_corpus_bytes)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_corpus_bytes)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_corpus_bytes)]
fn vec_slices(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter.push_slices(black_box(&FIELDS)).expect("valid benchmark fields");
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    check(output.len(), rows);
    (black_box(output), rows)
}

// `push` hands its buffer back rather than owning a sink, so this drains it
// once the buffer has filled — the pattern the front end exists for. The drain
// is inside the measured region because it is part of what the caller pays.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH, ENCODE, "push")]
#[bench::rows_1(args = (1), setup = push_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = push_state, teardown = drop_it)]
fn push(state: PushState) -> usize {
    let (mut emitter, rows) = state;
    let mut written = 0_usize;
    for _ in 0..rows {
        for chunk in emitter
            .push_slices(black_box(&FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"))
        {
            written += chunk.len();
        }
    }
    if let Some(tail) = emitter.finish().unwrap_or_else(|error| panic!("benchmark output failed: {error}")) {
        written += tail.len();
    }
    black_box(check(written, rows))
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH_RECORD, ENCODE, "push_record")]
#[bench::rows_1(args = (1), setup = push_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = push_state, teardown = drop_it)]
fn push_record(state: PushState) -> usize {
    let (mut emitter, rows) = state;
    let mut written = 0;
    for _ in 0..rows {
        for chunk in emitter.push(black_box(FIELDS)).expect("valid benchmark fields") {
            written += chunk.len();
        }
    }
    if let Some(tail) = emitter.finish().expect("valid benchmark tail") {
        written += tail.len();
    }
    black_box(check(written, rows))
}

#[apply(benchmark!)]
#[metabench::benchmark(CSV_WRITER, ENCODE, "csv_writer")]
#[bench::rows_1(args = (1), setup = csv_state, teardown = check_corpus_bytes)]
#[bench::rows_10(args = (10), setup = csv_state, teardown = check_corpus_bytes)]
#[bench::rows_100(args = (100), setup = csv_state, teardown = check_corpus_bytes)]
#[bench::rows_1000(args = (1000), setup = csv_state, teardown = check_corpus_bytes)]
fn csv_writer(state: CsvState) -> (Vec<u8>, usize) {
    let (mut writer, rows) = state;
    for _ in 0..rows {
        writer
            .write_record(black_box(FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = writer
        .into_inner()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    check(output.len(), rows);
    (black_box(output), rows)
}

/// Short rows for pooled accumulation plus final `Vec` materialization (`vec_growth`).
///
/// Unlike preallocated `IoWriter` sinks, `BytesWriter` accumulates short rows
/// in pooled chunks from `GlobalPool` and then allocates a contiguous `Vec` and
/// copies the pooled slices in `finish_vec` (`BytesView::to_vec`). That final
/// materialization is inside the timed region; the workload does not grow an
/// initially empty `Vec` per record. The `vec_growth` case ID is preserved for
/// historical continuity.
static GROWTH_FIELDS: [&[u8]; 4] = [b"42", b"126", b"7", b"19"];

fn growth_state(rows: usize) -> VecState {
    let emitter = BytesWriter::<Csv>::new(options(), memory()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (emitter, rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(VEC_GROWTH, ENCODE, "vec_growth")]
#[bench::rows_10000(args = (10_000), setup = growth_state, teardown = drop_it)]
fn vec_growth(state: VecState) -> (usize, Vec<u8>) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_slices(black_box(&GROWTH_FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    assert_eq!(output.len(), rows * corpus_len(&GROWTH_FIELDS), "benchmark wrote the wrong bytes");
    (black_box(output.len()), output)
}

#[apply(benchmark!)]
#[metabench::benchmark(VEC_ENCODE, ENCODE, "vec_encode")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_row_count)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_row_count)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_row_count)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_row_count)]
fn vec_encode(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_encoded(black_box(&CITY))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(VEC_SERIALIZE, ENCODE, "vec_serialize")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_row_count)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_row_count)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_row_count)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_row_count)]
fn vec_serialize(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_serialized(black_box(&CITY))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(CSV_SERIALIZE, ENCODE, "csv_serialize")]
#[bench::rows_1(args = (1), setup = csv_state, teardown = check_row_count)]
#[bench::rows_10(args = (10), setup = csv_state, teardown = check_row_count)]
#[bench::rows_100(args = (100), setup = csv_state, teardown = check_row_count)]
#[bench::rows_1000(args = (1000), setup = csv_state, teardown = check_row_count)]
fn csv_serialize(state: CsvState) -> (Vec<u8>, usize) {
    let (mut writer, rows) = state;
    for _ in 0..rows {
        writer
            .serialize(black_box(&CITY))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = writer
        .into_inner()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

// Runtime-format and one-call typed cases: `vec_encode` and `vec_serialize` run
// the static `Csv` format, while these twins run the same rows through `Dynamic`
// holding `FormatOptions::CSV` and through the one-call entry points.
//
// A body reached from two cases has two callers, and the inliner then keeps it
// out of line in both, charging each case for the other's presence. So
// `encode_to_vec` takes `EntryCity`, a twin of `City`, and does not share
// `City`'s encoder with `vec_encode`. `serialize_to_vec` keeps `City`: its
// serializer body is out of line already, and a second record type would
// instead share the per-field serializer methods that body inlines.

#[derive(Clone, CsvEncode)]
struct EntryCity {
    city: &'static str,
    state: &'static str,
    population: u32,
    latitude: f64,
    longitude: f64,
    coastal: bool,
}

static ENTRY_CITY: EntryCity = EntryCity {
    city: "Boston",
    state: "Massachusetts",
    population: 4_500_000,
    latitude: 42.3601,
    longitude: -71.0589,
    coastal: true,
};

type DynamicState = (BytesWriter<'static, Dynamic>, usize);

fn dynamic_state(rows: usize) -> DynamicState {
    let emitter = BytesWriter::<Dynamic>::with_options(FormatOptions::CSV, options(), memory())
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (emitter, rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(VEC_ENCODE_DYNAMIC, ENCODE, "vec_encode_dynamic")]
#[bench::rows_100(args = (100), setup = dynamic_state, teardown = check_row_count)]
#[bench::rows_1000(args = (1000), setup = dynamic_state, teardown = check_row_count)]
fn vec_encode_dynamic(state: DynamicState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_encoded(black_box(&CITY))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(VEC_SERIALIZE_DYNAMIC, ENCODE, "vec_serialize_dynamic")]
#[bench::rows_100(args = (100), setup = dynamic_state, teardown = check_row_count)]
#[bench::rows_1000(args = (1000), setup = dynamic_state, teardown = check_row_count)]
fn vec_serialize_dynamic(state: DynamicState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_serialized(black_box(&CITY))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(ENCODE_TO_VEC, ENCODE, "encode_to_vec")]
#[bench::rows_100(args = (100), teardown = check_row_count)]
#[bench::rows_1000(args = (1000), teardown = check_row_count)]
fn encode_to_vec(rows: usize) -> (Vec<u8>, usize) {
    let output = coseva::encode_to_vec(
        core::iter::repeat_n(black_box(&ENTRY_CITY).clone(), rows),
        FormatOptions::CSV,
        options(),
    )
    .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(SERIALIZE_TO_VEC, ENCODE, "serialize_to_vec")]
#[bench::rows_100(args = (100), teardown = check_row_count)]
#[bench::rows_1000(args = (1000), teardown = check_row_count)]
fn serialize_to_vec(rows: usize) -> (Vec<u8>, usize) {
    let output = coseva::serde::serialize_to_vec(core::iter::repeat_n(black_box(&CITY), rows), FormatOptions::CSV, options())
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[derive(Clone, CsvEncode)]
struct SegmentRow(u32, u32, u32, u32);

struct CountedWriter<'a>(&'a Cell<usize>);

impl Write for CountedWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.set(self.0.get() + buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[apply(benchmark!)]
#[metabench::benchmark(ENCODE_SEGMENTS, ENCODE, "encode_segments")]
#[bench::rows_100(args = (100))]
#[bench::rows_1000(args = (1000))]
fn encode_segments(rows: usize) -> usize {
    let bytes = Cell::new(0);
    let parts = coseva::encode_to_segments_with(
        4096,
        core::iter::repeat_n(black_box(SegmentRow(1, 2, 3, 4)), rows),
        FormatOptions::CSV,
        options(),
        |_| Ok(CountedWriter(&bytes)),
    )
    .expect("valid segment output");
    assert_eq!(bytes.get(), rows * 8);
    assert_eq!(parts, (rows * 8).div_ceil(4096));
    black_box(bytes.get())
}

/// A 127-byte text field that needs no quotes under the default format.
///
/// The main corpus fields are all shorter than the quoting predicate's block
/// width, so no other case reaches its wide-field arm. Four 127-byte fields
/// force the predicate to scan every byte through that wide-field arm.
const WIDE_TEXT: &str =
    "Boston Massachusetts Suffolk United States North America Eastern coastal harbor colonial seaport historic walkable and so on ok";

#[derive(Clone, CsvEncode)]
struct WideText {
    first: &'static str,
    second: &'static str,
    third: &'static str,
    fourth: &'static str,
}

static WIDE_TEXT_ROW: WideText = WideText {
    first: WIDE_TEXT,
    second: WIDE_TEXT,
    third: WIDE_TEXT,
    fourth: WIDE_TEXT,
};

const WIDE_TEXT_ROW_LEN: usize = 4 * WIDE_TEXT.len() + 4;

const _: () = assert!(WIDE_TEXT.len() == 127);

fn wide_text_sink(rows: usize) -> (Vec<u8>, usize) {
    (Vec::with_capacity(WIDE_TEXT_ROW_LEN * rows), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_TEXT_WRITER, ENCODE, "wide_text_writer")]
#[bench::rows_100(args = (100), setup = wide_text_sink, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = wide_text_sink, teardown = drop_it)]
fn wide_text_writer(state: (Vec<u8>, usize)) -> Vec<u8> {
    let (mut output, rows) = state;
    encode_to_writer(
        &mut output,
        core::iter::repeat_n(black_box(&WIDE_TEXT_ROW).clone(), rows),
        FormatOptions::CSV,
        options(),
    )
    .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    assert_eq!(output.len(), rows * WIDE_TEXT_ROW_LEN, "benchmark wrote the wrong bytes");
    black_box(output)
}

// Narrow and wide staging: typed emission against static CSV slice emission.
//
// Native `push_encoded` and Serde `push_serialized` write fields directly,
// without staging them in a `ByteRecord`. Each width writes the same string-only
// row three ways through `BytesWriter<Csv>`: static CSV slice emission
// (`push_slices`), native `push_encoded`, and Serde `push_serialized`. The
// difference between `*_direct` and `*_encode`/`*_serialize` is the typed path's
// overhead over framing pre-split slices, with float formatting excluded.
//
// Historical baseline from an earlier dynamic-baseline run (marginal
// instructions per record, `(rows_1000 - rows_100) / 900`; do not compare
// directly against the current static `BytesWriter<Csv>` `*_direct` setup):
//
// | Width       | Direct | Encode | Serialize |
// |-------------|--------|--------|-----------|
// | narrow (2)  |    317 |    171 |       300 |
// | wide (12)   |   1040 |    806 |      1412 |

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_DIRECT, STAGING, "narrow_direct")]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_narrow_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_narrow_rows)]
fn narrow_direct(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_slices(black_box(&NARROW_FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_ENCODE, STAGING, "narrow_encode")]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_narrow_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_narrow_rows)]
fn narrow_encode(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_encoded(black_box(&NARROW))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_SERIALIZE, STAGING, "narrow_serialize")]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_narrow_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_narrow_rows)]
fn narrow_serialize(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_serialized(black_box(&NARROW))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_DIRECT, STAGING, "wide_direct")]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = check_wide_rows)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = check_wide_rows)]
fn wide_direct(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_slices(black_box(&WIDE_FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_ENCODE, STAGING, "wide_encode")]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = check_wide_rows)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = check_wide_rows)]
fn wide_encode(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_encoded(black_box(&WIDE))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_SERIALIZE, STAGING, "wide_serialize")]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = check_wide_rows)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = check_wide_rows)]
fn wide_serialize(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_serialized(black_box(&WIDE))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

// Field-at-a-time builder (`begin_record`/`write_field`/`finish`) against
// static CSV slice emission. The builder stages fields in a reusable
// `ByteRecord` held on the emitter, so it avoids per-record allocation and pays
// only the per-field copy and record bookkeeping.
//
// Historical comparison against the earlier baseline (marginal instructions per
// record, `(rows_1000 - rows_100) / 900`):
//
// | Case            | Direct | Builder | Ratio |
// |-----------------|--------|---------|-------|
// | narrow (2)      |    317 |     375 | 1.18x |
// | wide (12)       |   1040 |    1622 | 1.56x |

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_BUILDER, STAGING, "narrow_builder")]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_narrow_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_narrow_rows)]
fn narrow_builder(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    let _expected = build_rows(&mut emitter, rows, black_box(&NARROW_FIELDS));
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_BUILDER, STAGING, "wide_builder")]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = check_wide_rows)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = check_wide_rows)]
fn wide_builder(state: VecState) -> (Vec<u8>, usize) {
    let (mut emitter, rows) = state;
    let _expected = build_rows(&mut emitter, rows, black_box(&WIDE_FIELDS));
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

/// Row count for activated quoting, escaping, and policy cases.
const MODE_ROWS: usize = 1000;

static NECESSARY_FIELDS: [&[u8]; 4] = [b"plain", b"a,b", b"say \"hi\"", b"line\nbreak"];
static ALWAYS_FIELDS: [&[u8]; 2] = [b"plain", b"42"];
static NEVER_FIELDS: [&[u8]; 2] = [b"plain", b"42"];
static NON_NUMERIC_FIELDS: [&[u8]; 2] = [b"42", b"plain"];
static RAW_FIELDS: [&[u8]; 2] = [b"a,b", b"x\"y"];
static DOUBLE_QUOTE_FIELDS: [&[u8]; 1] = [b"say \"hi\""];
static BACKSLASH_FIELDS: [&[u8]; 1] = [b"say \"hi\\there\""];
static MYSQL_FIELDS: [&[u8]; 2] = [b"say \"hi\"", b"line\nbreak"];
static UNQUOTED_FIELDS: [&[u8]; 2] = [b"a,b", b"line\nbreak"];
static ACTIVATED_FIELDS: [&[u8]; 2] = [b"a,b", b"say \"hi\""];
static NULLABLE_FIELDS: [Option<&[u8]>; 4] = [None, Some(b""), Some(b"\\N"), Some(b"value")];
static POLICY_FIELDS: [&[u8]; 2] = [b"a||b", b"line@@break"];
static LONG_ACTIVATED_FIELD: [u8; 1024] = {
    let mut field = [b'x'; 1024];
    field[0] = b',';
    field[1023] = b'"';
    field
};
static LONG_ACTIVATED_FIELDS: [&[u8]; 1] = [&LONG_ACTIVATED_FIELD];
static LONG_ACTIVATED_ROW: [u8; 1028] = {
    let mut row = [b'x'; 1028];
    row[0] = b'"';
    row[1] = b',';
    row[1024] = b'"';
    row[1025] = b'"';
    row[1026] = b'"';
    row[1027] = b'\n';
    row
};

#[derive(Clone, Copy)]
enum PolicySinkKind {
    Vec,
    Io,
    Push,
}

enum PolicySink {
    Vec(Box<BytesWriter<'static, Dynamic>>),
    Io(Box<IoWriter<'static, Vec<u8>, Dynamic>>),
    Push(Box<RecordWriter<'static, Dynamic>>, Vec<u8>),
}

struct PolicyState {
    sink: PolicySink,
    nullable: bool,
    expected: &'static [u8],
}

struct PolicyResult {
    output: Vec<u8>,
    expected: &'static [u8],
}

fn policy_state(kind: PolicySinkKind, format: FormatOptions, nullable: bool, expected: &'static [u8]) -> PolicyState {
    let capacity = expected.len() * MODE_ROWS;
    let emit_options = options().output_chunk_size(NonZeroUsize::new(capacity).expect("nonzero"));
    let sink = match kind {
        PolicySinkKind::Vec => PolicySink::Vec(Box::new(
            BytesWriter::with_options(format, emit_options, memory()).expect("valid benchmark format"),
        )),
        PolicySinkKind::Io => PolicySink::Io(Box::new(
            IoWriter::with_options(Vec::with_capacity(capacity), format, emit_options, memory()).expect("valid benchmark format"),
        )),
        PolicySinkKind::Push => PolicySink::Push(
            Box::new(RecordWriter::with_options(format, emit_options, memory()).expect("valid benchmark format")),
            Vec::with_capacity(capacity),
        ),
    };
    PolicyState { sink, nullable, expected }
}

fn run_policy(state: PolicyState) -> PolicyResult {
    let PolicyState { sink, nullable, expected } = state;
    let output = match sink {
        PolicySink::Vec(mut emitter) => {
            for _ in 0..MODE_ROWS {
                if nullable {
                    emitter
                        .push_nullable(black_box(NULLABLE_FIELDS))
                        .expect("valid nullable benchmark fields");
                } else {
                    emitter.push_slices(black_box(&POLICY_FIELDS)).expect("valid benchmark fields");
                }
            }
            emitter.finish_vec().expect("valid policy output")
        }
        PolicySink::Io(mut emitter) => {
            for _ in 0..MODE_ROWS {
                if nullable {
                    emitter
                        .push_nullable(black_box(NULLABLE_FIELDS))
                        .expect("valid nullable benchmark fields");
                } else {
                    emitter.push(black_box(POLICY_FIELDS)).expect("valid benchmark fields");
                }
            }
            emitter.finish().expect("benchmark sink is writable");
            emitter.into_inner().unwrap_or_else(|_| panic!("benchmark writer did not finish"))
        }
        PolicySink::Push(mut emitter, mut output) => {
            for _ in 0..MODE_ROWS {
                let chunks = if nullable {
                    emitter
                        .push_nullable(black_box(NULLABLE_FIELDS))
                        .expect("valid nullable benchmark fields")
                } else {
                    emitter.push_slices(black_box(&POLICY_FIELDS)).expect("valid benchmark fields")
                };
                for chunk in chunks {
                    append_view(&mut output, chunk);
                }
            }
            if let Some(tail) = emitter.finish().expect("valid policy tail") {
                append_view(&mut output, tail);
            }
            output
        }
    };
    black_box(PolicyResult { output, expected })
}

fn check_policy(result: PolicyResult) {
    assert_eq!(result.output.len(), result.expected.len() * MODE_ROWS);
    for row in result.output.chunks_exact(result.expected.len()) {
        assert_eq!(row, result.expected, "benchmark wrote the wrong policy bytes");
    }
    drop(result);
}

#[apply(benchmark!)]
#[metabench::benchmark(POLICY_NULLS, ACTIVATED_GROUP, "policy_nulls")]
#[bench::vec_postgres(args = (PolicySinkKind::Vec, FormatOptions::CSV.nulls(Nulls::PostgresCsv), true, b",\"\",\\N,value\n"), setup = policy_state, teardown = check_policy)]
#[bench::io_postgres(args = (PolicySinkKind::Io, FormatOptions::CSV.nulls(Nulls::PostgresCsv), true, b",\"\",\\N,value\n"), setup = policy_state, teardown = check_policy)]
#[bench::push_postgres(args = (PolicySinkKind::Push, FormatOptions::CSV.nulls(Nulls::PostgresCsv), true, b",\"\",\\N,value\n"), setup = policy_state, teardown = check_policy)]
#[bench::vec_mysql(args = (PolicySinkKind::Vec, FormatOptions::CSV.nulls(Nulls::Mysql), true, b"\\N,,\"\\N\",value\n"), setup = policy_state, teardown = check_policy)]
#[bench::io_mysql(args = (PolicySinkKind::Io, FormatOptions::CSV.nulls(Nulls::Mysql), true, b"\\N,,\"\\N\",value\n"), setup = policy_state, teardown = check_policy)]
#[bench::push_mysql(args = (PolicySinkKind::Push, FormatOptions::CSV.nulls(Nulls::Mysql), true, b"\\N,,\"\\N\",value\n"), setup = policy_state, teardown = check_policy)]
fn policy_nulls(state: PolicyState) -> PolicyResult {
    run_policy(state)
}

#[cfg(feature = "multibyte")]
#[apply(benchmark!)]
#[metabench::benchmark(POLICY_MULTIBYTE, ACTIVATED_GROUP, "policy_multibyte")]
#[bench::vec(args = (PolicySinkKind::Vec, FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@"), false, b"\"a||b\"||\"line@@break\"@@"), setup = policy_state, teardown = check_policy)]
#[bench::io(args = (PolicySinkKind::Io, FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@"), false, b"\"a||b\"||\"line@@break\"@@"), setup = policy_state, teardown = check_policy)]
#[bench::push(args = (PolicySinkKind::Push, FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@"), false, b"\"a||b\"||\"line@@break\"@@"), setup = policy_state, teardown = check_policy)]
fn policy_multibyte(state: PolicyState) -> PolicyResult {
    run_policy(state)
}

type ModeInput = (FormatOptions, &'static [&'static [u8]], &'static [u8]);
type ModeState = (BytesWriter<'static, Dynamic>, &'static [&'static [u8]], &'static [u8]);

fn mode_state(input: ModeInput) -> ModeState {
    let (format, fields, expected) = input;
    let emitter = BytesWriter::<Dynamic>::with_options(format, options(), memory())
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (emitter, fields, expected)
}

fn run_mode(state: ModeState) -> Vec<u8> {
    let (mut emitter, fields, expected) = state;
    for _ in 0..MODE_ROWS {
        emitter
            .push_slices(fields)
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    assert_eq!(output.len(), expected.len() * MODE_ROWS);
    for row in output.chunks_exact(expected.len()) {
        assert_eq!(row, expected, "benchmark wrote the wrong bytes");
    }
    black_box(output)
}

#[apply(benchmark_large!)]
#[metabench::benchmark(QUOTING_LONG, ACTIVATED_GROUP, "quoting_long")]
#[bench::rows_1000(args = ((FormatOptions::CSV, &LONG_ACTIVATED_FIELDS, &LONG_ACTIVATED_ROW)), setup = mode_state, teardown = drop_it)]
fn quoting_long(state: ModeState) -> Vec<u8> {
    run_mode(state)
}

// rustfmt re-indents multi-line attributes in this body further on every run.
#[rustfmt::skip]
macro_rules! mode_case {
    ($identity:ident, $name:ident, $label:literal, $format:expr, $fields:expr, $expected:expr) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($identity, ACTIVATED_GROUP, $label)]
        #[bench::rows_1000(
            args = (($format, &$fields, $expected)),
            setup = mode_state,
            teardown = drop_it
        )]
        fn $name(state: ModeState) -> Vec<u8> {
            run_mode(state)
        }
    };
}

mode_case!(
    QUOTING_NECESSARY,
    quoting_necessary,
    "quoting_necessary",
    FormatOptions::CSV.quoting(Quoting::Necessary),
    NECESSARY_FIELDS,
    b"plain,\"a,b\",\"say \"\"hi\"\"\",\"line\nbreak\"\n"
);
mode_case!(
    QUOTING_ALWAYS,
    quoting_always,
    "quoting_always",
    FormatOptions::CSV.quoting(Quoting::Always),
    ALWAYS_FIELDS,
    b"\"plain\",\"42\"\n"
);
mode_case!(
    QUOTING_NEVER,
    quoting_never,
    "quoting_never",
    FormatOptions::CSV.quoting(Quoting::Never),
    NEVER_FIELDS,
    b"plain,42\n"
);
// `is_numeric` in `emit.rs` decides every field this case writes: a byte
// scan recognizes the plain `[sign] digits [. digits]` shape without a UTF-8
// validation or an `f64` parse, falling back to the exact parse for anything
// else (exponents, `inf`/`nan`, and so on). Measured on this row at 1000
// rows, the case costs 628,441 Callgrind instructions. The scan is cheap here
// because most of `NON_NUMERIC_FIELDS` is plain text it rejects in the first
// byte it reads.
mode_case!(
    QUOTING_NON_NUMERIC,
    quoting_non_numeric,
    "quoting_non_numeric",
    FormatOptions::CSV.quoting(Quoting::NonNumeric),
    NON_NUMERIC_FIELDS,
    b"42,\"plain\"\n"
);
mode_case!(
    QUOTING_RAW,
    quoting_raw,
    "quoting_raw",
    FormatOptions::CSV.quoting(Quoting::Raw),
    RAW_FIELDS,
    b"a,b,x\"y\n"
);
mode_case!(
    ESCAPE_DOUBLE_QUOTE,
    escape_double_quote,
    "escape_double_quote",
    FormatOptions::CSV.escape(Escape::DoubleQuote),
    DOUBLE_QUOTE_FIELDS,
    b"\"say \"\"hi\"\"\"\n"
);
mode_case!(
    ESCAPE_BACKSLASH,
    escape_backslash,
    "escape_backslash",
    FormatOptions::CSV.escape(Escape::Backslash(b'\\')),
    BACKSLASH_FIELDS,
    b"\"say \\\"hi\\\\there\\\"\"\n"
);
mode_case!(
    ESCAPE_MYSQL,
    escape_mysql,
    "escape_mysql",
    FormatOptions::CSV.escape(Escape::Mysql).quoting(Quoting::Never),
    MYSQL_FIELDS,
    b"say \\\"hi\\\",line\\nbreak\n"
);
mode_case!(
    ESCAPE_UNQUOTED,
    escape_unquoted,
    "escape_unquoted",
    FormatOptions::CSV.escape(Escape::Unquoted(b'\\')).quoting(Quoting::Never),
    UNQUOTED_FIELDS,
    b"a\\,b,line\\\nbreak\n"
);

type TypedModeState = (BytesWriter<'static, Dynamic>, &'static [u8]);

fn typed_mode_state(_: ()) -> TypedModeState {
    let expected = b"\"a,b\",\"say \"\"hi\"\"\"\n".as_slice();
    let emitter = BytesWriter::<Dynamic>::with_options(FormatOptions::CSV, options(), memory())
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (emitter, expected)
}

fn check_typed_mode(output: Vec<u8>, expected: &[u8]) -> Vec<u8> {
    assert_eq!(output.len(), expected.len() * MODE_ROWS);
    for row in output.chunks_exact(expected.len()) {
        assert_eq!(row, expected, "benchmark wrote the wrong bytes");
    }
    black_box(output)
}

#[apply(benchmark!)]
#[metabench::benchmark(ACTIVATED_RAW, ACTIVATED_GROUP, "activated_raw")]
#[bench::rows_1000(args = (()), setup = typed_mode_state, teardown = drop_it)]
fn activated_raw(state: TypedModeState) -> Vec<u8> {
    let (mut emitter, expected) = state;
    for _ in 0..MODE_ROWS {
        emitter
            .push_slices(black_box(&ACTIVATED_FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    check_typed_mode(output, expected)
}

#[apply(benchmark!)]
#[metabench::benchmark(ACTIVATED_NATIVE, ACTIVATED_GROUP, "activated_native")]
#[bench::rows_1000(args = (()), setup = typed_mode_state, teardown = drop_it)]
fn activated_native(state: TypedModeState) -> Vec<u8> {
    let (mut emitter, expected) = state;
    for _ in 0..MODE_ROWS {
        emitter
            .push_encoded(black_box(&ACTIVATED))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    check_typed_mode(output, expected)
}

#[apply(benchmark!)]
#[metabench::benchmark(ACTIVATED_SERDE, ACTIVATED_GROUP, "activated_serde")]
#[bench::rows_1000(args = (()), setup = typed_mode_state, teardown = drop_it)]
fn activated_serde(state: TypedModeState) -> Vec<u8> {
    let (mut emitter, expected) = state;
    for _ in 0..MODE_ROWS {
        emitter
            .push_serialized(black_box(&ACTIVATED))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    check_typed_mode(output, expected)
}

/// Output chunk size for the deterministic scripted-sink drain benchmarks.
const SINK_BUFFER: usize = 8 * 1024;
const PARTIAL_WRITE: usize = 1024;
/// Enough rows of [`SinkShape::Variable`] for over 1,000 drains of [`SINK_BUFFER`].
const VARIABLE_ROWS: usize = 40_000;

#[derive(Clone, Copy)]
enum SinkShape {
    Small,
    Threshold,
    Oversized,
    Variable,
}

#[derive(Clone, Copy)]
enum SinkMode {
    Full,
    Partial,
}

#[derive(Clone, Copy)]
enum SinkOperation {
    IoWriter,
    EncodeToWriter,
}

#[derive(CsvEncode)]
struct SinkRow {
    value: String,
}

/// Deterministic in-memory `Write` sink for drain and short-write benchmarks.
///
/// The capture buffer is allocated in setup and write-bound checks use
/// fixed-size state so `--allocations` reflects writer-buffer activity rather
/// than sink capture or trace-vector growth. Timed runs still include the sink's
/// byte copies and short-write handling; previously published allocation totals
/// in `docs/PERF.md` included the original per-write trace vectors.
struct ScriptedSink {
    bytes: Vec<u8>,
    accepted_bytes: usize,
    offers_bounded: bool,
    accepts_bounded: bool,
    flushes: usize,
    limit: usize,
}

impl ScriptedSink {
    fn new(limit: usize, output_len: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(output_len),
            accepted_bytes: 0,
            offers_bounded: true,
            accepts_bounded: true,
            flushes: 0,
            limit,
        }
    }
}

impl Write for ScriptedSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let accepted = buf.len().min(self.limit);
        self.offers_bounded &= !buf.is_empty() && buf.len() <= SINK_BUFFER;
        self.accepts_bounded &= accepted > 0 && accepted <= self.limit;
        self.accepted_bytes += accepted;
        self.bytes.extend_from_slice(&buf[..accepted]);
        Ok(accepted)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

struct SinkState {
    rows: Vec<SinkRow>,
    expected: Vec<u8>,
    sink: ScriptedSink,
    operation: SinkOperation,
}

struct SinkResult {
    sink: ScriptedSink,
    expected: Vec<u8>,
}

fn sink_rows(shape: SinkShape) -> Vec<SinkRow> {
    let widths: Vec<usize> = match shape {
        SinkShape::Small => vec![2048],
        SinkShape::Threshold => vec![96; 200],
        // The first oversized drain releases its excess capacity. The second
        // retains it for reuse, two ordinary drains release it one generation
        // later, and the final oversized row grows the buffer again.
        SinkShape::Oversized => {
            let mut widths = vec![16 * 1024, 16 * 1024];
            widths.extend([63; 256]);
            widths.push(16 * 1024);
            widths
        }
        // Widths cycle through 40 to 400 bytes, so the record that crosses
        // the drain threshold overshoots it by a different amount each time,
        // as mixed-length free-text exports do. Run with `--allocations` to
        // count the writer buffer's grow and shrink reallocations across drains.
        SinkShape::Variable => (0..VARIABLE_ROWS).map(|index| 40 + index * 97 % 361).collect(),
    };
    widths
        .into_iter()
        .enumerate()
        .map(|(index, width)| SinkRow {
            value: char::from(b'a' + u8::try_from(index % 26).expect("bounded"))
                .to_string()
                .repeat(width),
        })
        .collect()
}

fn sink_state(input: (SinkShape, SinkMode, SinkOperation)) -> SinkState {
    let (shape, mode, operation) = input;
    let rows = sink_rows(shape);
    let mut expected = Vec::new();
    for row in &rows {
        expected.extend_from_slice(row.value.as_bytes());
        expected.push(b'\n');
    }
    let limit = match mode {
        SinkMode::Full => usize::MAX,
        SinkMode::Partial => PARTIAL_WRITE,
    };
    let sink = ScriptedSink::new(limit, expected.len());
    SinkState {
        rows,
        expected,
        sink,
        operation,
    }
}

fn check_sink(SinkResult { sink, expected }: SinkResult) {
    assert_eq!(sink.bytes, expected, "scripted sink must receive the exact encoded document");
    assert_eq!(sink.accepted_bytes, expected.len(), "scripted sink must accept all document bytes");
    assert!(
        sink.offers_bounded,
        "scripted sink offers must stay bounded by the output chunk size"
    );
    assert!(sink.accepts_bounded, "scripted sink accepts must respect the partial-write limit");
    assert_eq!(sink.flushes, 1, "the public operation must flush the sink exactly once");
}

#[apply(benchmark!)]
#[metabench::benchmark(SINK_DRAIN, SINK_BACKED, "sink_drain")]
#[bench::io_full_small(
    args = ((SinkShape::Small, SinkMode::Full, SinkOperation::IoWriter)),
    setup = sink_state,
    teardown = check_sink
)]
#[bench::io_partial_small(
    args = ((SinkShape::Small, SinkMode::Partial, SinkOperation::IoWriter)),
    setup = sink_state,
    teardown = check_sink
)]
#[bench::encode_full_threshold(
    args = ((SinkShape::Threshold, SinkMode::Full, SinkOperation::EncodeToWriter)),
    setup = sink_state,
    teardown = check_sink
)]
#[bench::encode_partial_threshold(
    args = ((SinkShape::Threshold, SinkMode::Partial, SinkOperation::EncodeToWriter)),
    setup = sink_state,
    teardown = check_sink
)]
#[bench::io_full_oversized(
    args = ((SinkShape::Oversized, SinkMode::Full, SinkOperation::IoWriter)),
    setup = sink_state,
    teardown = check_sink
)]
#[bench::encode_partial_oversized(
    args = ((SinkShape::Oversized, SinkMode::Partial, SinkOperation::EncodeToWriter)),
    setup = sink_state,
    teardown = check_sink
)]
#[bench::io_full_variable(
    args = ((SinkShape::Variable, SinkMode::Full, SinkOperation::IoWriter)),
    setup = sink_state,
    teardown = check_sink
)]
fn sink_drain(state: SinkState) -> SinkResult {
    let SinkState {
        rows,
        expected,
        sink,
        operation,
    } = state;
    let sink_chunk = NonZeroUsize::new(SINK_BUFFER).expect("nonzero");
    let sink = match operation {
        SinkOperation::IoWriter => {
            let mut emitter = IoWriter::with_options(
                sink,
                FormatOptions::CSV,
                EmitOptions::new()
                    .headers(coseva::config::WriteHeaders::None)
                    .output_chunk_size(sink_chunk),
                memory(),
            )
            .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
            for row in black_box(&rows) {
                emitter
                    .push([row.value.as_bytes()])
                    .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
            }
            emitter.finish().unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
            emitter.into_inner().unwrap_or_else(|_| panic!("benchmark writer did not finish"))
        }
        SinkOperation::EncodeToWriter => {
            let mut sink = sink;
            encode_to_writer(
                &mut sink,
                black_box(rows),
                FormatOptions::CSV,
                EmitOptions::new()
                    .headers(coseva::config::WriteHeaders::None)
                    .output_chunk_size(sink_chunk),
            )
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
            sink
        }
    };
    SinkResult {
        sink: black_box(sink),
        expected,
    }
}

fn append_state(rows: usize, quoted: bool) -> (Cursor<Vec<u8>>, usize) {
    let row: &[u8] = if quoted { b"\"a\nb\",c,d\n" } else { b"a,b,c\n" };
    let input = row.repeat(rows);
    let len = input.len();
    (Cursor::new(input), len)
}

#[apply(benchmark!)]
#[metabench::benchmark(APPEND_EXISTING, ENCODE, "append_existing")]
#[bench::plain_100(args = (100, false), setup = append_state, teardown = drop_it)]
#[bench::plain_1000(args = (1000, false), setup = append_state, teardown = drop_it)]
#[bench::quoted_100(args = (100, true), setup = append_state, teardown = drop_it)]
#[bench::quoted_1000(args = (1000, true), setup = append_state, teardown = drop_it)]
fn append_existing(state: (Cursor<Vec<u8>>, usize)) -> Vec<u8> {
    let (sink, len) = state;
    let mut emitter = IoWriter::<_, Csv>::new_append(sink, options(), memory()).expect("valid input");
    emitter.push(["d", "e", "f"]).expect("valid fields");
    emitter.finish().expect("valid output");
    let output = emitter
        .into_inner()
        .unwrap_or_else(|_| panic!("benchmark writer did not finish"))
        .into_inner();
    assert_eq!(output.len(), len + 6);
    black_box(output)
}

const OVERSIZED_RECORD_LEN: usize = 256 * 1024;
static OVERSIZED_FIELD: LazyLock<Vec<u8>> = LazyLock::new(|| vec![b'x'; OVERSIZED_RECORD_LEN]);

fn writer_reclaim_state(oversized: bool) -> (RecordWriter<'static, Csv>, usize) {
    let mut writer = RecordWriter::<Csv>::new(options(), memory()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    if oversized {
        for chunk in writer
            .push([OVERSIZED_FIELD.as_slice()])
            .unwrap_or_else(|error| panic!("benchmark setup failed: {error}"))
        {
            drop(black_box(chunk));
        }
    } else {
        for chunk in writer
            .push_slices(&FIELDS)
            .unwrap_or_else(|error| panic!("benchmark setup failed: {error}"))
        {
            drop(black_box(chunk));
        }
    }
    (writer, 100)
}

#[apply(benchmark!)]
#[metabench::benchmark(WRITER_STAGING_RECLAIM, ENCODE, "writer_staging_reclaim")]
#[bench::after_oversized(args = (true), setup = writer_reclaim_state, teardown = drop_it)]
#[bench::normal_drain(args = (false), setup = writer_reclaim_state, teardown = drop_it)]
fn writer_staging_reclaim(state: (RecordWriter<'static, Csv>, usize)) -> usize {
    let (mut writer, rows) = state;
    let mut total = 0_usize;
    if let Some(chunk) = writer.flush().unwrap_or_else(|error| panic!("benchmark flush failed: {error}")) {
        total += chunk.len();
    }
    for _ in 0..rows {
        for chunk in writer
            .push_slices(black_box(&FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"))
        {
            total += chunk.len();
        }
    }
    if let Some(chunk) = writer.finish().unwrap_or_else(|error| panic!("benchmark finish failed: {error}")) {
        total += chunk.len();
    }
    assert!(total >= rows * ROW_LEN, "benchmark wrote too few bytes");
    black_box(total)
}

const MULTICHUNK_CHUNK: usize = 4 * 1024;

#[derive(Clone, Copy)]
enum MultiChunkMode {
    Push,
    Builder,
}

fn io_multichunk_state(mode: MultiChunkMode) -> (IoWriter<'static, Vec<u8>, Csv>, MultiChunkMode) {
    let chunk_size = NonZeroUsize::new(MULTICHUNK_CHUNK).expect("nonzero");
    let writer = IoWriter::<_, Csv>::new(
        Vec::with_capacity(OVERSIZED_RECORD_LEN + 16),
        options().output_chunk_size(chunk_size),
        memory(),
    )
    .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (writer, mode)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_MULTICHUNK_RECORD, SINK_BACKED, "io_multichunk_record")]
#[bench::push_256k(args = (MultiChunkMode::Push), setup = io_multichunk_state, teardown = drop_it)]
#[bench::builder_256k(args = (MultiChunkMode::Builder), setup = io_multichunk_state, teardown = drop_it)]
fn io_multichunk_record(state: (IoWriter<'static, Vec<u8>, Csv>, MultiChunkMode)) -> Vec<u8> {
    let (mut writer, mode) = state;
    let field = black_box(OVERSIZED_FIELD.as_slice());
    match mode {
        MultiChunkMode::Push => {
            writer
                .push([field])
                .unwrap_or_else(|error| panic!("benchmark push failed: {error}"));
        }
        MultiChunkMode::Builder => {
            let mut record = writer
                .begin_record()
                .unwrap_or_else(|error| panic!("benchmark begin_record failed: {error}"));
            record
                .write_field(field)
                .unwrap_or_else(|error| panic!("benchmark write_field failed: {error}"));
            record
                .finish()
                .unwrap_or_else(|error| panic!("benchmark record finish failed: {error}"));
        }
    }
    writer.finish().unwrap_or_else(|error| panic!("benchmark finish failed: {error}"));
    let output = writer.into_inner().unwrap_or_else(|_| panic!("benchmark writer did not finish"));
    assert_eq!(output.len(), OVERSIZED_RECORD_LEN + 1);
    black_box(output)
}

#[derive(Clone, Copy)]
enum UnquotedSimdKind {
    PlainAvx2,
    PlainSse2,
    EscapeHeavyAvx2,
    EscapeHeavySse2,
}

#[derive(Clone, CsvEncode)]
struct UnquotedPair {
    left: &'static str,
    right: &'static str,
}

static PLAIN_AVX2_FIELD: &str = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ01";
static PLAIN_SSE2_FIELD: &str = "abcdefghijklmnopqrstuvwxyz012345";
static ESCAPE_HEAVY_AVX2_FIELD: &str = "a,b\"c\\d\ne,f\"g\\h\ni,j\"k\\l\nm,n\"o\\p\nq,r\"s\\t\nu,v\"w\\x\ny,z\"0\\1\n2,3\"4\\5\n";
static ESCAPE_HEAVY_SSE2_FIELD: &str = "a,b\"c\\d\ne,f\"g\\h\ni,j\"k\\l\nm,n\"o\\p\n";

const _: () = assert!(PLAIN_AVX2_FIELD.len() == 64);
const _: () = assert!(PLAIN_SSE2_FIELD.len() == 32);
const _: () = assert!(ESCAPE_HEAVY_AVX2_FIELD.len() == 64);
const _: () = assert!(ESCAPE_HEAVY_SSE2_FIELD.len() == 32);

fn unquoted_simd_state(input: (UnquotedSimdKind, usize)) -> (UnquotedPair, usize) {
    let (kind, rows) = input;
    let field = match kind {
        UnquotedSimdKind::PlainAvx2 => PLAIN_AVX2_FIELD,
        UnquotedSimdKind::PlainSse2 => PLAIN_SSE2_FIELD,
        UnquotedSimdKind::EscapeHeavyAvx2 => ESCAPE_HEAVY_AVX2_FIELD,
        UnquotedSimdKind::EscapeHeavySse2 => ESCAPE_HEAVY_SSE2_FIELD,
    };
    (UnquotedPair { left: field, right: field }, rows)
}

#[apply(benchmark!)]
#[metabench::benchmark(UNQUOTED_ESCAPE_SIMD, ACTIVATED_GROUP, "unquoted_escape_simd")]
#[bench::plain_avx2_1000(args = ((UnquotedSimdKind::PlainAvx2, MODE_ROWS)), setup = unquoted_simd_state, teardown = drop_it)]
#[bench::plain_sse2_1000(args = ((UnquotedSimdKind::PlainSse2, MODE_ROWS)), setup = unquoted_simd_state, teardown = drop_it)]
#[bench::escape_heavy_avx2_1000(args = ((UnquotedSimdKind::EscapeHeavyAvx2, MODE_ROWS)), setup = unquoted_simd_state, teardown = drop_it)]
#[bench::escape_heavy_sse2_1000(args = ((UnquotedSimdKind::EscapeHeavySse2, MODE_ROWS)), setup = unquoted_simd_state, teardown = drop_it)]
#[bench::escape_heavy_avx2_fresh(args = ((UnquotedSimdKind::EscapeHeavyAvx2, 1)), setup = unquoted_simd_state, teardown = drop_it)]
fn unquoted_escape_simd(state: (UnquotedPair, usize)) -> Vec<u8> {
    let (row, rows) = state;
    let format = FormatOptions::CSV.quoting(Quoting::Never).escape(Escape::Unquoted(b'\\'));
    let output = coseva::encode_to_vec(core::iter::repeat_n(black_box(&row).clone(), rows), format, options())
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    assert!(output.len() >= rows * (row.left.len() + row.right.len() + 2));
    black_box(output)
}

macro_rules! encode_suite {
    ($($extra:ident),*) => {
        suite!(
    ENCODE_SEGMENTS,
    VEC,
    IO,
    PUSH,
    VEC_SLICES,
    PUSH_RECORD,
    CSV_WRITER,
    VEC_GROWTH,
    VEC_ENCODE,
    VEC_SERIALIZE,
    CSV_SERIALIZE,
    VEC_ENCODE_DYNAMIC,
    VEC_SERIALIZE_DYNAMIC,
    ENCODE_TO_VEC,
    SERIALIZE_TO_VEC,
    WIDE_TEXT_WRITER,
    NARROW_DIRECT,
    NARROW_ENCODE,
    NARROW_SERIALIZE,
    NARROW_BUILDER,
    WIDE_DIRECT,
    WIDE_ENCODE,
    WIDE_SERIALIZE,
    WIDE_BUILDER,
    QUOTING_NECESSARY,
    QUOTING_LONG,
    POLICY_NULLS,
    QUOTING_ALWAYS,
    QUOTING_NEVER,
    QUOTING_NON_NUMERIC,
    QUOTING_RAW,
    ESCAPE_DOUBLE_QUOTE,
    ESCAPE_BACKSLASH,
    ESCAPE_MYSQL,
    ESCAPE_UNQUOTED,
    ACTIVATED_RAW,
    ACTIVATED_NATIVE,
    ACTIVATED_SERDE,
    SINK_DRAIN,
    APPEND_EXISTING,
    WRITER_STAGING_RECLAIM,
    IO_MULTICHUNK_RECORD,
    UNQUOTED_ESCAPE_SIMD,
    $($extra,)*
        );
    };
}

#[cfg(feature = "multibyte")]
encode_suite!(POLICY_MULTIBYTE);
#[cfg(not(feature = "multibyte"))]
encode_suite!();
