// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The customer matrix: five record shapes across three front ends, over five
//! documents that look like files people actually have.
//!
//! Every other suite in this directory answers a question about this crate's
//! internals — what a header lookup costs, what quoting costs, what the
//! structural scan costs. This one answers the only question a person choosing
//! a CSV parser actually asks: *for a file like mine, read the way I intend to
//! read it, what does this cost, and what does the alternative cost?*
//!
//! It is rendered into [`docs/PERF.md`](../../docs/PERF.md) by
//! `scripts/perf_report.rs`, which reads this suite plus the isolated owned-byte
//! suites. Nothing in that file is transcribed by hand.
//!
//! # The matrix
//!
//! Five ways to get at a record, each across `slice`, `io` and `push`:
//!
//! | Shape          | What it gives you                                        | `csv` counterpart |
//! |----------------|----------------------------------------------------------|-------------------|
//! | `record`       | fields borrowed from the input                           | none              |
//! | `text_record`  | an owned UTF-8 `TextRecord` with contiguous storage      | `StringRecord`    |
//! | `byte_record`  | an owned `ByteRecord` with contiguous storage            | `ByteRecord`      |
//! | `decoded`      | a struct, via `#[derive(CsvDecode)]`                     | none              |
//! | `deserialized` | a struct, via Serde                                      | Serde             |
//!
//! Two of the five have no `csv` counterpart at all. `csv` has no borrowed
//! record form — its `StringRecord` always owns — and no typed decoding of its
//! own beyond Serde. Those rows are published anyway, labelled as having no
//! comparison, because a capability the alternative does not have is a result
//! and hiding it would make the table look narrower than the crate is. What
//! would not be honest is printing them beside a `csv` number they did not
//! race against, which is why the column says so explicitly.
//!
//! # The documents
//!
//! Generated, not scraped; see [`documents`] for what each shape stresses and
//! why generated data is the right call for a benchmark. All five fixtures
//! share a named `value` column (along with `name`), while column order varies:
//! `spreadsheet` places `id` before `name` and `value` and quotes its text
//! fields while leaving `id` and `value` unquoted. Because the readers resolve
//! headers from the first record, the typed rows decode the same `value`
//! schema across all five documents regardless of column position.
//!
//! The additional `multifield_*` cases use eight typed columns at widths 8
//! and 128: identifiers, UTF-8 names, signed deltas, scores, booleans, optional
//! quoted notes, statuses and cities. Native and Serde paths borrow or own
//! their text; Serde also decodes status enums and whole records into maps.
//! Owned outputs use preallocated vectors and remain alive until teardown.
//! These cases use PostgreSQL CSV's unquoted-empty NULL convention so both
//! decoders exercise `Some` and `None` with the same interpretation.
//!
//! # Reading these numbers
//!
//! Instruction counts, not time. They are reproducible to the instruction,
//! which is what makes a 2% change meaningful, but they do not model cache
//! behaviour or branch prediction, and a document large enough to fall out of
//! L2 will not be modeled well by any of them. Treat them as a strong signal
//! about work done and a weak one about wall clock.
//!
//! Every case checks an expectation computed by the generator rather than by a
//! parse, and `tests/benchmark_parity.rs` runs the same assertions without
//! valgrind. What each family checks differs:
//! - Original record cases (`record_*`, `text_record_*`, `byte_record_*`)
//!   assert the aggregate decoded field byte length (`documents::check`).
//! - Single-column typed cases (`decoded_*`, `deserialized_*`) assert the
//!   aggregate sum of `value` (`documents::check_values`).
//! - Both aggregate sums catch omissions and most unescape failures that alter
//!   totals, but can miss same-length textual substitutions or offsetting
//!   numeric errors.
//! - The `multifield_*` cases assert exact record counts plus a
//!   content-sensitive checksum (`check_multifield`), and `multifield_maps`
//!   non-linearly mixes each header with its paired value so swapping values
//!   between headers changes the aggregate.
//!
//! # Current configuration
//!
//! For the customer matrix baseline and its provenance, see
//! [`docs/PERF.md`](../../docs/PERF.md). In the checked-in engine:
//! - Streaming retries allow one retry on a resumed record before falling back
//!   to a boundary scan after a second refusal.
//! - Owned counted parsing checks a 128-byte prefix first so short quoted rows
//!   stay on the native owned parser instead of materializing borrowed spans.
//! - Packed owned parsing pads a final partial vector block once per record
//!   instead of discarding the packed prefix, and absorbed push reads use the
//!   owned parser directly.
//!
//! # Historical development experiments (not the `PERF.md` baseline)
//!
//! The tables below record isolated development-time before/after comparisons
//! measured on clean `x86_64` Rust 1.100.1 builds with different configurations
//! and document totals than the published per-record baseline in `PERF.md`. Do
//! not compare these experiment totals directly against `PERF.md`.
//!
//! Streaming retry experiment (control always scans a resumed record before
//! retrying; optimized permits one retry before scanning; slice counts
//! unchanged, `window.rs` 32–8,192-byte windows passing):
//!
//! | Case | Control instructions/document | Optimized instructions/document |
//! |------|------------------------------:|--------------------------------:|
//! | `record_io/prose` | 863,402 | 838,695 |
//! | `record_push/prose` | 874,047 | 829,252 |
//! | `record_io/wide` | 2,189,620 | 1,687,383 |
//! | `record_push/wide` | 2,650,725 | 1,722,435 |
//! | `decoded_io/wide` | 1,615,494 | 1,113,257 |
//! | `decoded_push/wide` | 2,076,974 | 1,148,684 |
//!
//! Newline-counting experiment (control disables only counted parsing while
//! keeping retry and quoted-probe gates; 662-record prose document; 128-byte
//! prefix gate avoids an earlier 33% spreadsheet regression, leaving 2.3% on
//! `TextRecord` Io and 1.9% on `TextRecord` Push):
//!
//! | Case | Before | After |
//! |------|-------:|------:|
//! | `record_io/prose` | 1,037,468 | 838,695 |
//! | `record_push/prose` | 1,023,181 | 829,252 |
//! | `text_record_io/prose` | 1,436,717 | 1,222,065 |
//! | `text_record_push/prose` | 1,441,874 | 1,242,572 |
//!
//! Packed-owned padded-tail experiment (wide document; push saves 10.9% and
//! 11.6%, slice and Io trade up to 1.0%; a discarded per-block incomplete-tail
//! check regressed full blocks and was not retained):
//!
//! | Case | Before | After |
//! |------|-------:|------:|
//! | `byte_record_push` | 3,268,276 | 2,910,704 |
//! | `text_record_push` | 3,273,129 | 2,893,023 |
//! | `byte_record_slice` | 2,378,403 | 2,391,291 |
//! | `text_record_slice` | 2,364,388 | 2,384,766 |
//! | `text_record_io` | 2,773,701 | 2,801,571 |

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::collections::BTreeMap;
use std::hint::black_box;
use std::io::Cursor;
use std::sync::OnceLock;

use coseva::TextRecord;
use coseva::config::{Headers, ParseOptions};
use coseva::encoding::CsvDecode;
use coseva::format::{Csv, PostgresCopyCsv};
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const MATRIX: &str = "matrix";

#[path = "documents.rs"]
mod documents;

use documents::{Document, check, check_values, document};

/// Buffer size in bytes passed to both benchmarked crates.
///
/// Using `csv`'s 8 KiB default ensures comparisons reflect parser work rather
/// than differing buffer capacities.
const BUFFER: usize = 8 * 1024;

/// Single-column typed row decoded by header name across the five documents.
///
/// All five fixtures expose a named `value` column even though column order
/// varies (for example, `spreadsheet` places `id` and `name` before `value`).
/// The `multifield_*` cases below separately measure eight-column borrowed and
/// owned schemas.
#[derive(CsvDecode)]
struct Row {
    value: u64,
}

#[derive(serde::Deserialize)]
struct SerdeRow {
    value: u64,
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(BUFFER)
}

fn drop_it<T>(value: T) {
    drop(value);
}

type SliceState = (SliceReader<'static, Csv>, &'static Document);
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, &'static Document);
type PushState = (ByteReader<Csv>, &'static Document);
type CsvState = (::csv::Reader<Cursor<&'static [u8]>>, &'static Document);

fn slice_state(name: &'static str) -> SliceState {
    let document = document(name);
    let parser = SliceReader::<Csv>::new(&document.bytes, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, document)
}

fn io_state(name: &'static str) -> IoState {
    let document = document(name);
    let parser = IoReader::<_, Csv>::new(Cursor::new(&*document.bytes), options())
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, document)
}

fn push_state(name: &'static str) -> PushState {
    let document = document(name);
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, document)
}

// The generated benchmark module below takes the `csv` name, so the crate
// itself is reached through an absolute path everywhere in this file.
fn csv_state(name: &'static str) -> CsvState {
    let document = document(name);
    let reader = ::csv::ReaderBuilder::new()
        .has_headers(true)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(&*document.bytes));
    (reader, document)
}

macro_rules! bail {
    ($result:expr) => {
        $result.unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    };
}

#[apply(benchmark!)]
#[metabench::benchmark(RECORD_SLICE, MATRIX, "record_slice")]
#[bench::metrics(args = ("metrics"), setup = slice_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = slice_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = slice_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = slice_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = slice_state, teardown = drop_it)]
fn record_slice(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, document) = state;
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        let record = bail!(line.record());
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    (black_box(check(total, document)), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(RECORD_IO, MATRIX, "record_io")]
#[bench::metrics(args = ("metrics"), setup = io_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = io_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = io_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = io_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = io_state, teardown = drop_it)]
fn record_io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>) {
    let (mut parser, document) = state;
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        let record = bail!(line.record());
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    (black_box(check(total, document)), parser)
}

fn drain_record<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = bail!(items.next_line()) {
        let record = bail!(line.record());
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(RECORD_PUSH, MATRIX, "record_push")]
#[bench::metrics(args = ("metrics"), setup = push_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = push_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = push_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = push_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = push_state, teardown = drop_it)]
fn record_push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, document) = state;
    let input = &*document.bytes;
    let mut total = 0_u64;
    for slice in input.chunks(BUFFER) {
        let mut items = bail!(parser.push(slice));
        total = total.wrapping_add(drain_record(&mut items));
    }
    let mut tail = bail!(parser.finish());
    total = total.wrapping_add(drain_record(&mut tail));
    (black_box(check(total, document)), tail)
}

#[apply(benchmark!)]
#[metabench::benchmark(TEXT_RECORD_SLICE, MATRIX, "text_record_slice")]
#[bench::metrics(args = ("metrics"), setup = slice_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = slice_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = slice_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = slice_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = slice_state, teardown = drop_it)]
fn text_record_slice(state: SliceState) -> (u64, SliceReader<'static, Csv>, TextRecord) {
    let (mut parser, document) = state;
    let mut record = TextRecord::new();
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        bail!(line.read_text_record_into(&mut record));
        for index in 0..record.len() {
            total = total.wrapping_add(record.get(index).map_or(0, str::len) as u64);
        }
    }
    (black_box(check(total, document)), parser, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(TEXT_RECORD_IO, MATRIX, "text_record_io")]
#[bench::metrics(args = ("metrics"), setup = io_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = io_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = io_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = io_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = io_state, teardown = drop_it)]
fn text_record_io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, TextRecord) {
    let (mut parser, document) = state;
    let mut record = TextRecord::new();
    let mut total = 0_u64;
    while bail!(parser.read_text_record_into(&mut record)) {
        for index in 0..record.len() {
            total = total.wrapping_add(record.get(index).map_or(0, str::len) as u64);
        }
    }
    (black_box(check(total, document)), parser, record)
}

fn drain_text_record<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>, record: &mut TextRecord) -> u64 {
    let mut total = 0_u64;
    while bail!(items.read_text_record_into(record)) {
        for index in 0..record.len() {
            total = total.wrapping_add(record.get(index).map_or(0, str::len) as u64);
        }
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(TEXT_RECORD_PUSH, MATRIX, "text_record_push")]
#[bench::metrics(args = ("metrics"), setup = push_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = push_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = push_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = push_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = push_state, teardown = drop_it)]
fn text_record_push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, TextRecord) {
    let (mut parser, document) = state;
    let mut record = TextRecord::new();
    let input = &*document.bytes;
    let mut total = 0_u64;
    for slice in input.chunks(BUFFER) {
        let mut items = bail!(parser.push(slice));
        total = total.wrapping_add(drain_text_record(&mut items, &mut record));
    }
    let mut tail = bail!(parser.finish());
    total = total.wrapping_add(drain_text_record(&mut tail, &mut record));
    (black_box(check(total, document)), tail, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(DECODED_SLICE, MATRIX, "decoded_slice")]
#[bench::metrics(args = ("metrics"), setup = slice_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = slice_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = slice_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = slice_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = slice_state, teardown = drop_it)]
fn decoded_slice(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, document) = state;
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        let row: Row = bail!(line.decoded());
        total = total.wrapping_add(row.value);
    }
    (black_box(check_values(total, document)), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(DECODED_IO, MATRIX, "decoded_io")]
#[bench::metrics(args = ("metrics"), setup = io_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = io_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = io_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = io_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = io_state, teardown = drop_it)]
fn decoded_io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>) {
    let (mut parser, document) = state;
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        let row: Row = bail!(line.decoded());
        total = total.wrapping_add(row.value);
    }
    (black_box(check_values(total, document)), parser)
}

fn drain_decoded<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = bail!(items.next_line()) {
        let row: Row = bail!(line.decoded());
        total = total.wrapping_add(row.value);
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(DECODED_PUSH, MATRIX, "decoded_push")]
#[bench::metrics(args = ("metrics"), setup = push_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = push_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = push_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = push_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = push_state, teardown = drop_it)]
fn decoded_push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, document) = state;
    let input = &*document.bytes;
    let mut total = 0_u64;
    for slice in input.chunks(BUFFER) {
        let mut items = bail!(parser.push(slice));
        total = total.wrapping_add(drain_decoded(&mut items));
    }
    let mut tail = bail!(parser.finish());
    total = total.wrapping_add(drain_decoded(&mut tail));
    (black_box(check_values(total, document)), tail)
}

#[apply(benchmark!)]
#[metabench::benchmark(DESERIALIZED_SLICE, MATRIX, "deserialized_slice")]
#[bench::metrics(args = ("metrics"), setup = slice_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = slice_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = slice_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = slice_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = slice_state, teardown = drop_it)]
fn deserialized_slice(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, document) = state;
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        let row: SerdeRow = bail!(line.deserialized());
        total = total.wrapping_add(row.value);
    }
    (black_box(check_values(total, document)), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(DESERIALIZED_IO, MATRIX, "deserialized_io")]
#[bench::metrics(args = ("metrics"), setup = io_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = io_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = io_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = io_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = io_state, teardown = drop_it)]
fn deserialized_io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>) {
    let (mut parser, document) = state;
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        let row: SerdeRow = bail!(line.deserialized());
        total = total.wrapping_add(row.value);
    }
    (black_box(check_values(total, document)), parser)
}

fn drain_deserialized<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = bail!(items.next_line()) {
        let row: SerdeRow = bail!(line.deserialized());
        total = total.wrapping_add(row.value);
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(DESERIALIZED_PUSH, MATRIX, "deserialized_push")]
#[bench::metrics(args = ("metrics"), setup = push_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = push_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = push_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = push_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = push_state, teardown = drop_it)]
fn deserialized_push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, document) = state;
    let input = &*document.bytes;
    let mut total = 0_u64;
    for slice in input.chunks(BUFFER) {
        let mut items = bail!(parser.push(slice));
        total = total.wrapping_add(drain_deserialized(&mut items));
    }
    let mut tail = bail!(parser.finish());
    total = total.wrapping_add(drain_deserialized(&mut tail));
    (black_box(check_values(total, document)), tail)
}

#[apply(benchmark!)]
#[metabench::benchmark(TEXT_RECORD_CSV, MATRIX, "text_record_csv")]
#[bench::metrics(args = ("metrics"), setup = csv_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = csv_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = csv_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = csv_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = csv_state, teardown = drop_it)]
fn text_record_csv(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::StringRecord) {
    let (mut reader, document) = state;
    let mut record = ::csv::StringRecord::new();
    let mut total = 0_u64;
    while bail!(reader.read_record(&mut record)) {
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    (black_box(check(total, document)), reader, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(DESERIALIZED_CSV, MATRIX, "deserialized_csv")]
#[bench::metrics(args = ("metrics"), setup = csv_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = csv_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = csv_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = csv_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = csv_state, teardown = drop_it)]
fn deserialized_csv(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>) {
    let (mut reader, document) = state;
    let mut total = 0_u64;
    let mut iter = reader.deserialize::<SerdeRow>();
    for row in &mut iter {
        total = total.wrapping_add(bail!(row).value);
    }
    (black_box(check_values(total, document)), reader)
}

#[derive(serde::Deserialize)]
enum Status {
    Pending,
    Active,
    Closed,
}

impl AsRef<str> for Status {
    fn as_ref(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Active => "Active",
            Self::Closed => "Closed",
        }
    }
}

fn text_checksum(text: &str) -> u64 {
    text.bytes()
        .fold(1_u64, |sum, byte| sum.wrapping_mul(257).wrapping_add(u64::from(byte)))
}

#[expect(clippy::too_many_arguments, reason = "one argument per field of the measured eight-column schema")]
fn row_checksum(id: u64, name: &str, delta: i64, score: f64, active: bool, note: Option<&str>, status: &str, city: &str) -> u64 {
    [
        id,
        text_checksum(name),
        delta.cast_unsigned(),
        score.to_bits(),
        u64::from(active),
        note.map_or(17, |text| text_checksum(text).wrapping_add(1)),
        text_checksum(status),
        text_checksum(city),
    ]
    .into_iter()
    .fold(0_u64, |sum, field| sum.wrapping_mul(65599).wrapping_add(field))
}

macro_rules! row {
        ($name:ident $(<$lifetime:lifetime>)?, $derive:path, $text:ty, $status:ty $(, $note_attr:meta)?) => {
            #[derive($derive)]
            struct $name $(<$lifetime>)? {
                id: u64,
                name: $text,
                delta: i64,
                score: f64,
                active: bool,
                $(#[$note_attr])?
                note: Option<$text>,
                status: $status,
                city: $text,
            }

            impl $(<$lifetime>)? $name $(<$lifetime>)? {
                fn checksum(&self) -> u64 {
                    row_checksum(
                        self.id, self.name.as_ref(), self.delta, self.score,
                        self.active, self.note.as_ref().map(AsRef::as_ref),
                        self.status.as_ref(), self.city.as_ref(),
                    )
                }
            }
        };
    }

row!(NativeRef<'a>, CsvDecode, &'a str, &'a str);
row!(NativeOwned, CsvDecode, String, String);
row!(SerdeRef<'a>, serde::Deserialize, &'a str, Status, serde(borrow));
row!(SerdeOwned, serde::Deserialize, String, Status);

type Map = BTreeMap<String, String>;

struct Fixture {
    bytes: Vec<u8>,
    rows: usize,
    checksum: u64,
    map_checksum: u64,
}

fn map_entry_checksum(key: &str, value: &str) -> u64 {
    let key_hash = text_checksum(key);
    let value_hash = text_checksum(value);
    // Mix key and value non-linearly so swapping values between distinct
    // headers changes the order-independent sum across entries.
    let mixed = (key_hash.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ value_hash.rotate_left(17)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed ^ (mixed >> 31)
}

fn build(width: usize, rows: usize) -> Fixture {
    let mut headers = ["id", "name", "delta", "score", "active", "note", "status", "city"]
        .map(str::to_owned)
        .to_vec();
    headers.extend((8..width).map(|column| format!("extra_{column:03}")));
    let mut bytes = headers.join(",");
    bytes.push('\n');
    let mut checksum = 0_u64;
    let mut map_checksum = 0_u64;
    for index in 0..rows {
        let variant = index % 3;
        let id = 100_000 + index as u64 * 137;
        let name = ["Montréal", "東京", "Zürich"][variant];
        let delta = [-123_456_789_i64, 0, 987_654_321][variant];
        let score = [-12.5_f64, 0.125, 1234.5][variant];
        let active = variant != 1;
        let note = [Some("urgent, \"fragile\""), None, Some("cafe\u{301}")][variant];
        let status = ["Pending", "Active", "Closed"][variant];
        let city = ["Québec", "横浜", "Bern"][variant];
        checksum = checksum.wrapping_add(row_checksum(id, name, delta, score, active, note, status, city));
        let mut fields = vec![
            id.to_string(),
            name.to_owned(),
            delta.to_string(),
            score.to_string(),
            active.to_string(),
            note.unwrap_or("").to_owned(),
            status.to_owned(),
            city.to_owned(),
        ];
        fields.extend((8..width).map(|column| format!("ignored_{index}_{column}")));
        for (column, field) in fields.iter().enumerate() {
            map_checksum = map_checksum.wrapping_add(map_entry_checksum(&headers[column], field));
            if column != 0 {
                bytes.push(',');
            }
            if field.contains([',', '"', '\n']) {
                bytes.push('"');
                bytes.push_str(&field.replace('"', "\"\""));
                bytes.push('"');
            } else {
                bytes.push_str(field);
            }
        }
        bytes.push('\n');
    }
    Fixture {
        bytes: bytes.into_bytes(),
        rows,
        checksum,
        map_checksum,
    }
}

#[derive(Clone, Copy)]
enum FixtureShape {
    Narrow100,
    Narrow1000,
    Wide100,
    Wide1000,
}

impl FixtureShape {
    const fn slot_and_dimensions(self) -> (usize, usize, usize) {
        match self {
            Self::Narrow100 => (0, 8, 100),
            Self::Narrow1000 => (1, 8, 1000),
            Self::Wide100 => (2, 128, 100),
            Self::Wide1000 => (3, 128, 1000),
        }
    }
}

type TypedParser = SliceReader<'static, PostgresCopyCsv>;
type State = (TypedParser, &'static Fixture);
type OwnedState<T> = (State, Vec<T>);

fn state(shape: FixtureShape) -> State {
    static FIXTURES: [OnceLock<Fixture>; 4] = [const { OnceLock::new() }; 4];
    let (slot, width, rows) = shape.slot_and_dimensions();
    let fixture = FIXTURES[slot].get_or_init(|| build(width, rows));
    let parser = bail!(SliceReader::new(black_box(&fixture.bytes), options()));
    (parser, fixture)
}

fn owned_state<T>(shape: FixtureShape) -> OwnedState<T> {
    let state = state(shape);
    let records = Vec::with_capacity(state.1.rows);
    (state, records)
}

fn native_state(shape: FixtureShape) -> OwnedState<NativeOwned> {
    owned_state(shape)
}

fn serde_state(shape: FixtureShape) -> OwnedState<SerdeOwned> {
    owned_state(shape)
}

fn map_state(shape: FixtureShape) -> OwnedState<Map> {
    owned_state(shape)
}

fn check_multifield(total: u64, rows: usize, fixture: &Fixture) -> u64 {
    assert_eq!(rows, fixture.rows, "multifield decode missed records");
    assert_eq!(total, fixture.checksum, "multifield decode changed a field");
    black_box(total)
}

macro_rules! borrowed_bench {
    ($identity:ident, $function:ident, $label:literal, $kind:ident, $method:ident) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($identity, MATRIX, $label)]
        #[bench::narrow_100(args = (FixtureShape::Narrow100), setup = self::state, teardown = drop_it)]
        #[bench::narrow_1000(args = (FixtureShape::Narrow1000), setup = self::state, teardown = drop_it)]
        #[bench::wide_100(args = (FixtureShape::Wide100), setup = self::state, teardown = drop_it)]
        #[bench::wide_1000(args = (FixtureShape::Wide1000), setup = self::state, teardown = drop_it)]
        fn $function(state: State) -> (u64, TypedParser) {
            let (mut parser, fixture) = state;
            let mut total = 0_u64;
            let mut rows = 0;
            while let Some(mut line) = bail!(parser.next_line()) {
                let row: $kind<'_> = bail!(line.$method());
                total = total.wrapping_add(row.checksum());
                rows += 1;
            }
            (check_multifield(total, rows, fixture), parser)
        }
    };
}

borrowed_bench!(MULTIFIELD_DECODED_REF, decoded_ref, "multifield_decoded_ref", NativeRef, decoded);
borrowed_bench!(MULTIFIELD_SERDE_REF, serde_ref, "multifield_serde_ref", SerdeRef, deserialized);

macro_rules! owned_bench {
    ($identity:ident, $function:ident, $label:literal, $kind:ty, $setup:ident, $method:ident) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($identity, MATRIX, $label)]
        #[bench::narrow_100(args = (FixtureShape::Narrow100), setup = self::$setup, teardown = drop_it)]
        #[bench::narrow_1000(args = (FixtureShape::Narrow1000), setup = self::$setup, teardown = drop_it)]
        #[bench::wide_100(args = (FixtureShape::Wide100), setup = self::$setup, teardown = drop_it)]
        #[bench::wide_1000(args = (FixtureShape::Wide1000), setup = self::$setup, teardown = drop_it)]
        fn $function(state: OwnedState<$kind>) -> (u64, TypedParser, Vec<$kind>) {
            let ((mut parser, fixture), mut records) = state;
            let mut total = 0_u64;
            while let Some(mut line) = bail!(parser.next_line()) {
                let row: $kind = bail!(line.$method());
                total = total.wrapping_add(row.checksum());
                records.push(row);
            }
            (check_multifield(total, records.len(), fixture), parser, records)
        }
    };
}

owned_bench!(
    MULTIFIELD_DECODED_OWNED,
    decoded_owned,
    "multifield_decoded_owned",
    NativeOwned,
    native_state,
    decoded
);
owned_bench!(
    MULTIFIELD_SERDE_OWNED,
    serde_owned,
    "multifield_serde_owned",
    SerdeOwned,
    serde_state,
    deserialized
);

macro_rules! records_bench {
    ($identity:ident, $function:ident, $label:literal, $kind:ty, $setup:ident, $method:ident) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($identity, MATRIX, $label)]
        #[bench::narrow_100(args = (FixtureShape::Narrow100), setup = self::$setup, teardown = drop_it)]
        #[bench::narrow_1000(args = (FixtureShape::Narrow1000), setup = self::$setup, teardown = drop_it)]
        #[bench::wide_100(args = (FixtureShape::Wide100), setup = self::$setup, teardown = drop_it)]
        #[bench::wide_1000(args = (FixtureShape::Wide1000), setup = self::$setup, teardown = drop_it)]
        fn $function(state: OwnedState<$kind>) -> (u64, TypedParser, Vec<$kind>) {
            let ((mut parser, fixture), mut records) = state;
            let mut total = 0_u64;
            for row in parser.$method::<$kind>() {
                let row = bail!(row);
                total = total.wrapping_add(row.checksum());
                records.push(row);
            }
            (check_multifield(total, records.len(), fixture), parser, records)
        }
    };
}

records_bench!(
    MULTIFIELD_DECODED_RECORDS,
    decoded_records,
    "multifield_decoded_records",
    NativeOwned,
    native_state,
    decoded_records
);
records_bench!(
    MULTIFIELD_DESERIALIZED_RECORDS,
    deserialized_records,
    "multifield_deserialized_records",
    SerdeOwned,
    serde_state,
    deserialized_records
);

#[apply(benchmark!)]
#[metabench::benchmark(MULTIFIELD_MAPS, MATRIX, "multifield_maps")]
#[bench::narrow_100(args = (FixtureShape::Narrow100), setup = map_state, teardown = drop_it)]
#[bench::narrow_1000(args = (FixtureShape::Narrow1000), setup = map_state, teardown = drop_it)]
#[bench::wide_100(args = (FixtureShape::Wide100), setup = map_state, teardown = drop_it)]
#[bench::wide_1000(args = (FixtureShape::Wide1000), setup = map_state, teardown = drop_it)]
fn maps(state: OwnedState<Map>) -> (u64, TypedParser, Vec<Map>) {
    let ((mut parser, fixture), mut records) = state;
    let mut total = 0_u64;
    for row in parser.deserialized_records::<Map>() {
        let row = bail!(row);
        for (key, value) in &row {
            total = total.wrapping_add(map_entry_checksum(key, value));
        }
        records.push(row);
    }
    assert_eq!(records.len(), fixture.rows, "map decode missed records");
    assert_eq!(total, fixture.map_checksum, "map decode changed a field");
    (black_box(total), parser, records)
}
suite!(
    RECORD_SLICE,
    RECORD_IO,
    RECORD_PUSH,
    TEXT_RECORD_SLICE,
    TEXT_RECORD_IO,
    TEXT_RECORD_PUSH,
    DECODED_SLICE,
    DECODED_IO,
    DECODED_PUSH,
    DESERIALIZED_SLICE,
    DESERIALIZED_IO,
    DESERIALIZED_PUSH,
    TEXT_RECORD_CSV,
    DESERIALIZED_CSV,
    MULTIFIELD_DECODED_REF,
    MULTIFIELD_DECODED_OWNED,
    MULTIFIELD_SERDE_REF,
    MULTIFIELD_SERDE_OWNED,
    MULTIFIELD_DECODED_RECORDS,
    MULTIFIELD_DESERIALIZED_RECORDS,
    MULTIFIELD_MAPS,
);
