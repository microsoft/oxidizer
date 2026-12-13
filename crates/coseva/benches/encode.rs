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
//! Each case asserts the total bytes it produced, which pins the output to
//! exactly the corpus the read suites consume and stops a case drifting into
//! writing something cheaper.
//!
//! Row counts are 1, 10, 100 and 1000, as elsewhere. A single size conflates
//! what an emitter costs once with what it costs per record; only the
//! difference between sizes is a writing speed.
//!
//! # The cases
//!
//! `vec`, `io` and `push` write six borrowed slices through each of the three
//! emitters, against `csv_writer` doing the same through `csv::Writer`. The
//! three sinks are all in memory, so no case is measuring the operating
//! system.
//!
//! `vec_encode` writes the same row from a struct through `#[derive(CsvEncode)]`
//! and `vec_serialize` writes it through Serde, against `csv_serialize`. Read
//! against each other these say what native encoding saves, which is the same
//! question `decode` and `deserialize` ask of the read path.
//!
//! `vec_encode_dynamic` and `vec_serialize_dynamic` write the same struct rows
//! through a `VecEmitter<Dynamic>` that holds `FormatOptions::CSV`. Read
//! against `vec_encode` and `vec_serialize` they say what a runtime format
//! costs.
//!
//! # Results
//!
//! Clean `x86_64` Rust 1.100.1 builds compare the original Serde field path
//! against direct scalar emission and compile-time headerless specialization:
//!
//! | Case | Before Ir/record | After Ir/record |
//! |------|-----------------:|----------------:|
//! | `vec_serialize` | 1966 | 1724 |
//! | `serialize_to_vec` | 1980 | 1739 |
//! | `narrow_serialize` | 453 | 453 |
//! | `wide_serialize` | 1784 | 1545 |
//! | `vec_encode` | 1592 | 1592 |
//!
//! Header collection remains on the first headered record. The headerless
//! type removes that check from later fields. Nested values retain the
//! configured rejection or flattening behavior. Extra serializer inlining
//! produced no gain and is not retained.
//!
//! Borrowed slice emission keeps the static CSV format and writes each field
//! once. A clean comparison measured `vec` at 552 instructions per record
//! before specialization and 529 afterward. Separating first, middle, and
//! last fields makes the first-field flag constant and lowers it to 514.
//! The corresponding `push` costs are 559.59, 534.62, and 519.62.
//! `io` stays at 528.47. Fixed 8/4/2/1-byte copies increased `vec` to 659
//! instructions per record and are not retained.
//!
//! Append validation still makes one parsing pass. A separate static CSV
//! parser increased plain append validation from 409.99 to 421.99 instructions
//! per record. It reduced quoted validation from 640.89 to 636.89, but the
//! plain-input regression outweighs that gain. The runtime parser is retained.
//!
//! Reserving output from the first record reduced `encode_to_vec` allocations
//! from 14 to 5 at 1,000 rows. However, its instruction count rose from
//! 1,583,777 to 1,651,690. The same change increased `serialize_to_vec` from
//! 1,747,732 to 1,763,671 and `encode_segments` from 454,212 to 467,194.
//! These reservations are not retained because they regress fat-LTO workloads.
//! Index reservations use measured wire sizes and are evaluated separately.
//!
//! Extra `EncodeField` inlining also fails the dependent-build comparison.
//! `vec_encode` rose from 1,893,207 to 1,903,183 instructions at 1,000 rows,
//! and the narrow builder rose from 573,734 to 590,734. The dynamic encoder
//! saved about eight instructions per row, but the wider regression does not
//! justify keeping the annotations. Fat-LTO struct encoding was unchanged.
//!
//! The retained cold-path changes pass both encoding profiles after those
//! rejections. All dependent-build instruction counts are unchanged.
//! Fat-LTO totals differ by at most 32 instructions at 1,000 rows.
//! Native, Serde, segmented, and builder marginal costs are unchanged.
//! The signed-conversion and index suites record the retained gains separately.
//!
//! Unquoted emission retains its scalar loop. A word-based bulk-copy prototype
//! lowers long-field microbenchmark counts but raises the end-to-end
//! `escape_unquoted` count from 769,973 to 790,601 for 1,000 short records.
//! Threshold, prefix, dispatch, and inlining changes do not remove that
//! regression. The prototype remains in `needs_quotes.rs`, not production.
//! A fresh scalar-control rerun confirms 769,973 instructions. The final
//! combined production build costs 765,017 with the scalar path retained.
//!
//! Callgrind instruction counts. "Per record" is the marginal cost, taken from
//! the difference between 100 and 1000 rows so that whatever an emitter does
//! once falls out of it.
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

use std::hint::black_box;
use std::io::Write;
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
/// String fields keep the case measuring what typed emission itself costs —
/// framing a field and, before direct typed emission, staging it in a
/// [`ByteRecord`] — rather
/// than the `core::fmt` rendering of a float, which every path pays equally.
static NARROW_FIELDS: [&[u8]; 2] = [b"Boston", b"Massachusetts"];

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

/// The exact bytes a row of `fields` occupies once framed: every field, a
/// delimiter between each pair, and a terminating newline.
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

/// Write `rows` copies of `fields` through the field-at-a-time builder, and
/// return the byte count so the caller can black-box it.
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

/// Assert the case wrote exactly the corpus the read suites parse.
///
/// Asserted rather than assumed, so a case cannot quietly drift into writing
/// something shorter and still look comparable.
fn check(written: usize, rows: usize) -> usize {
    assert_eq!(written, rows * ROW_LEN, "benchmark wrote the wrong bytes");
    written
}

/// Assert the derive and Serde cases wrote as many rows as they were asked to.
///
/// Their rows are not byte-identical to the corpus — a `f64` renders through
/// its own formatting, not the corpus text — so these check the row count
/// rather than the exact width.
///
/// Run as a teardown rather than inside the body, because counting newlines is
/// a scan over the whole output and measuring it would add work to the typed
/// cases that the slice cases, whose check is a length comparison, never pay.
#[expect(
    clippy::naive_bytecount,
    reason = "this runs outside the measured region, where a dependency would not earn itself"
)]
fn check_rows((output, rows): (Vec<u8>, usize)) {
    if output.len() == rows * ROW_LEN {
        for row in output.as_chunks::<ROW_LEN>().0 {
            assert_eq!(row, ROW, "benchmark wrote different CSV bytes");
        }
        return;
    }
    let count = output.iter().filter(|&&byte| byte == b'\n').count();
    assert_eq!(count, rows, "benchmark wrote the wrong number of rows");
}

// ── setup: everything that is not per-record work ────────────────────────────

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

// ── the measured bodies ──────────────────────────────────────────────────────

#[apply(benchmark!)]
#[metabench::benchmark(VEC, ENCODE, "vec")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_rows)]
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
#[bench::rows_1(args = (1), setup = io_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = io_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = io_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = io_state, teardown = check_rows)]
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
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_rows)]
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
            written += chunk.unwrap_or_else(|error| panic!("benchmark output failed: {error}")).len();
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
            written += chunk.expect("valid benchmark chunk").len();
        }
    }
    if let Some(tail) = emitter.finish().expect("valid benchmark tail") {
        written += tail.len();
    }
    black_box(check(written, rows))
}

#[apply(benchmark!)]
#[metabench::benchmark(CSV_WRITER, ENCODE, "csv_writer")]
#[bench::rows_1(args = (1), setup = csv_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = csv_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = csv_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = csv_state, teardown = check_rows)]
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

// ── a growing sink ───────────────────────────────────────────────────────────
//
// Every other `emit_slices` case pre-sizes its sink, so none of them grows a
// vector while being measured. This one starts from an empty vector and writes
// short rows whose worst-case reservation (30 bytes) is far above what each
// row writes (12 bytes), which is the shape that exposes the growth policy of
// the per-record reservation. Run it with `--allocations`: every reallocation
// counts as one allocation.

/// A short row whose worst-case encoding is well over twice its actual size.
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

// ── the typed cases ──────────────────────────────────────────────────────────

#[apply(benchmark!)]
#[metabench::benchmark(VEC_ENCODE, ENCODE, "vec_encode")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_rows)]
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
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_rows)]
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
#[bench::rows_1(args = (1), setup = csv_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = csv_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = csv_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = csv_state, teardown = check_rows)]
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

// ── the typed cases under a runtime format ───────────────────────────────────
//
// `vec_encode` and `vec_serialize` run the static `Csv` format. These twins run
// the same rows through `Dynamic` holding `FormatOptions::CSV`, and through the
// one-call entry points, which choose their emitter from the format they are
// handed. Read against the static rows they say what a runtime format costs.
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
#[bench::rows_100(args = (100), setup = dynamic_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = dynamic_state, teardown = check_rows)]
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
#[bench::rows_100(args = (100), setup = dynamic_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = dynamic_state, teardown = check_rows)]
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
#[bench::rows_100(args = (100), teardown = check_rows)]
#[bench::rows_1000(args = (1000), teardown = check_rows)]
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
#[bench::rows_100(args = (100), teardown = check_rows)]
#[bench::rows_1000(args = (1000), teardown = check_rows)]
fn serialize_to_vec(rows: usize) -> (Vec<u8>, usize) {
    let output = coseva::serde::serialize_to_vec(core::iter::repeat_n(black_box(&CITY), rows), FormatOptions::CSV, options())
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(output), rows)
}

#[derive(Clone, CsvEncode)]
struct SegmentRow(u32, u32, u32, u32);

struct CountedWriter<'a>(&'a std::cell::Cell<usize>);

impl std::io::Write for CountedWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.set(self.0.get() + buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[apply(benchmark!)]
#[metabench::benchmark(ENCODE_SEGMENTS, ENCODE, "encode_segments")]
#[bench::rows_100(args = (100))]
#[bench::rows_1000(args = (1000))]
fn encode_segments(rows: usize) -> usize {
    let bytes = std::cell::Cell::new(0);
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

// ── wide text fields through the default-format writer ───────────────────────
//
// The corpus fields are all shorter than the quoting predicate's block width,
// so no other case here reaches the predicate's wide-field arm. This row is
// four 127-byte text fields, none needing quotes, so the predicate reads every
// byte of every field.

/// A 127-byte text field that needs no quotes under the default format.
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

// ── narrow and wide: typed emission against direct dynamic emission ───────────
//
// Native `encode` and Serde `serialize` write fields directly, without staging
// them in a `ByteRecord`. These cases pin that. Each width writes the same row
// three ways: direct dynamic `emit_slices`, native `encode` and Serde
// `serialize`. The difference between `*_direct` and `*_encode`/`*_serialize`
// is the typed path's overhead over framing pre-split slices. String fields
// keep float formatting out of it, so what is left is framing.
//
// | Width       | Direct | Encode | Serialize |
// |-------------|--------|--------|-----------|
// | narrow (2)  |    317 |    171 |       300 |
// | wide (12)   |   1040 |    806 |      1412 |
//
// Marginal instructions per record, (rows_1000 - rows_100) / 900. Native
// `encode` is below its `*_direct` baseline at both widths. Serde `serialize`
// is below it on the narrow row and 36% above it on the wide row.

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_DIRECT, STAGING, "narrow_direct")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = drop_it)]
fn narrow_direct(state: VecState) -> (usize, Vec<u8>) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_slices(black_box(&NARROW_FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    assert_eq!(output.len(), rows * corpus_len(&NARROW_FIELDS), "benchmark wrote the wrong bytes");
    (black_box(output.len()), output)
}

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_ENCODE, STAGING, "narrow_encode")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_rows)]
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
#[bench::rows_1(args = (1), setup = vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = check_rows)]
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
#[bench::rows_1(args = (1), setup = wide_vec_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = wide_vec_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = drop_it)]
fn wide_direct(state: VecState) -> (usize, Vec<u8>) {
    let (mut emitter, rows) = state;
    for _ in 0..rows {
        emitter
            .push_slices(black_box(&WIDE_FIELDS))
            .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    }
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    assert_eq!(output.len(), rows * corpus_len(&WIDE_FIELDS), "benchmark wrote the wrong bytes");
    (black_box(output.len()), output)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_ENCODE, STAGING, "wide_encode")]
#[bench::rows_1(args = (1), setup = wide_vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = wide_vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = check_rows)]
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
#[bench::rows_1(args = (1), setup = wide_vec_state, teardown = check_rows)]
#[bench::rows_10(args = (10), setup = wide_vec_state, teardown = check_rows)]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = check_rows)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = check_rows)]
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

// ── the field-at-a-time builder, against the same rows written as slices ─────
//
// `begin_record`/`write_field`/`finish` is the third way to write a record, and
// the only one that does not know the whole record up front. It stages the
// fields in a `ByteRecord` and then emits that record, so it pays a copy of
// every field's bytes plus the record's bookkeeping on top of what `*_direct`
// pays to frame the same slices. Both widths are here because the staging cost
// is per field: the wide row is where it shows.
//
// | Case            | Direct | Builder | Ratio |
// |-----------------|--------|---------|-------|
// | narrow (2)      |    317 |     375 | 1.18x |
// | wide (12)       |   1040 |    1622 | 1.56x |
//
// Marginal instructions per record, (rows_1000 - rows_100) / 900.
//
// The staging record is held on the emitter and handed to each guard rather
// than allocated per record, so no case here allocates per record. What is
// left is the copy itself and the record's bookkeeping, which is what asking
// for a field-at-a-time API costs and cannot be given back.

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_BUILDER, STAGING, "narrow_builder")]
#[bench::rows_1(args = (1), setup = vec_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = vec_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = vec_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = vec_state, teardown = drop_it)]
fn narrow_builder(state: VecState) -> (usize, Vec<u8>) {
    let (mut emitter, rows) = state;
    let written = build_rows(&mut emitter, rows, black_box(&NARROW_FIELDS));
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(written), output)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_BUILDER, STAGING, "wide_builder")]
#[bench::rows_1(args = (1), setup = wide_vec_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = wide_vec_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = wide_vec_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = wide_vec_state, teardown = drop_it)]
fn wide_builder(state: VecState) -> (usize, Vec<u8>) {
    let (mut emitter, rows) = state;
    let written = build_rows(&mut emitter, rows, black_box(&WIDE_FIELDS));
    let output = emitter
        .finish_vec()
        .unwrap_or_else(|error| panic!("benchmark output failed: {error}"));
    (black_box(written), output)
}

// ── Activated quoting and escaping policies ─────────────────────────────────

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

fn policy_state(kind: usize, format: FormatOptions, nullable: bool, expected: &'static [u8]) -> PolicyState {
    let capacity = expected.len() * MODE_ROWS;
    let emit_options = options().output_chunk_size(NonZeroUsize::new(capacity).expect("nonzero"));
    let sink = match kind {
        0 => PolicySink::Vec(Box::new(
            BytesWriter::with_options(format, emit_options, memory()).expect("valid benchmark format"),
        )),
        1 => PolicySink::Io(Box::new(
            IoWriter::with_options(Vec::with_capacity(capacity), format, emit_options, memory()).expect("valid benchmark format"),
        )),
        2 => PolicySink::Push(
            Box::new(RecordWriter::with_options(format, emit_options, memory()).expect("valid benchmark format")),
            Vec::with_capacity(capacity),
        ),
        _ => panic!("invalid benchmark sink"),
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
                    append_view(&mut output, chunk.expect("valid policy chunk"));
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
#[bench::vec_postgres(args = (0, FormatOptions::CSV.nulls(Nulls::PostgresCsv), true, b",\"\",\\N,value\n"), setup = policy_state, teardown = check_policy)]
#[bench::io_postgres(args = (1, FormatOptions::CSV.nulls(Nulls::PostgresCsv), true, b",\"\",\\N,value\n"), setup = policy_state, teardown = check_policy)]
#[bench::push_postgres(args = (2, FormatOptions::CSV.nulls(Nulls::PostgresCsv), true, b",\"\",\\N,value\n"), setup = policy_state, teardown = check_policy)]
#[bench::vec_mysql(args = (0, FormatOptions::CSV.nulls(Nulls::Mysql), true, b"\\N,,\"\\N\",value\n"), setup = policy_state, teardown = check_policy)]
#[bench::io_mysql(args = (1, FormatOptions::CSV.nulls(Nulls::Mysql), true, b"\\N,,\"\\N\",value\n"), setup = policy_state, teardown = check_policy)]
#[bench::push_mysql(args = (2, FormatOptions::CSV.nulls(Nulls::Mysql), true, b"\\N,,\"\\N\",value\n"), setup = policy_state, teardown = check_policy)]
fn policy_nulls(state: PolicyState) -> PolicyResult {
    run_policy(state)
}

#[cfg(feature = "multibyte")]
#[apply(benchmark!)]
#[metabench::benchmark(POLICY_MULTIBYTE, ACTIVATED_GROUP, "policy_multibyte")]
#[bench::vec(args = (0, FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@"), false, b"\"a||b\"||\"line@@break\"@@"), setup = policy_state, teardown = check_policy)]
#[bench::io(args = (1, FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@"), false, b"\"a||b\"||\"line@@break\"@@"), setup = policy_state, teardown = check_policy)]
#[bench::push(args = (2, FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@"), false, b"\"a||b\"||\"line@@break\"@@"), setup = policy_state, teardown = check_policy)]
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

// ── Scripted sinks: deterministic drain and retry behavior ───────────────────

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

struct ScriptedSink {
    bytes: Vec<u8>,
    offered: Vec<usize>,
    accepted: Vec<usize>,
    flushes: usize,
    limit: usize,
}

impl ScriptedSink {
    fn new(limit: usize, output_len: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(output_len),
            offered: Vec::new(),
            accepted: Vec::new(),
            flushes: 0,
            limit,
        }
    }
}

impl Write for ScriptedSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let accepted = buf.len().min(self.limit);
        self.offered.push(buf.len());
        self.accepted.push(accepted);
        self.bytes.extend_from_slice(&buf[..accepted]);
        Ok(accepted)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

struct SinkState {
    rows: Vec<SinkRow>,
    expected: Vec<u8>,
    mode: SinkMode,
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
        // count the buffer's grow and shrink reallocations across the drains.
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
    SinkState {
        rows,
        expected,
        mode,
        operation,
    }
}

fn check_sink(SinkResult { sink, expected }: SinkResult) {
    assert_eq!(sink.bytes, expected, "scripted sink must receive the exact encoded document");
    assert_eq!(
        sink.accepted.iter().sum::<usize>(),
        expected.len(),
        "scripted sink must accept all document bytes"
    );
    assert!(
        sink.offered.iter().all(|&len| len > 0 && len <= SINK_BUFFER),
        "scripted sink offers must stay bounded by the output chunk size"
    );
    assert!(
        sink.accepted.iter().all(|&len| len > 0 && len <= sink.limit),
        "scripted sink accepts must respect the partial-write limit"
    );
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
    let limit = match state.mode {
        SinkMode::Full => usize::MAX,
        SinkMode::Partial => PARTIAL_WRITE,
    };
    let sink = ScriptedSink::new(limit, state.expected.len());
    let sink_chunk = NonZeroUsize::new(SINK_BUFFER).expect("nonzero");
    let sink = match state.operation {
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
            for row in black_box(&state.rows) {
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
                black_box(state.rows),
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
        expected: state.expected,
    }
}

fn append_state(rows: usize, quoted: bool) -> (std::io::Cursor<Vec<u8>>, usize) {
    let row: &[u8] = if quoted { b"\"a\nb\",c,d\n" } else { b"a,b,c\n" };
    let input = row.repeat(rows);
    let len = input.len();
    (std::io::Cursor::new(input), len)
}

#[apply(benchmark!)]
#[metabench::benchmark(APPEND_EXISTING, ENCODE, "append_existing")]
#[bench::plain_100(args = (100, false), setup = append_state, teardown = drop_it)]
#[bench::plain_1000(args = (1000, false), setup = append_state, teardown = drop_it)]
#[bench::quoted_100(args = (100, true), setup = append_state, teardown = drop_it)]
#[bench::quoted_1000(args = (1000, true), setup = append_state, teardown = drop_it)]
fn append_existing(state: (std::io::Cursor<Vec<u8>>, usize)) -> Vec<u8> {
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
    $($extra,)*
        );
    };
}

#[cfg(feature = "multibyte")]
encode_suite!(POLICY_MULTIBYTE);
#[cfg(not(feature = "multibyte"))]
encode_suite!();
