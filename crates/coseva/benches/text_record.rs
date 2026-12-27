// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reading records into a reusable owned [`TextRecord`], next to the `csv` crate.
//!
//! This is the end-to-end UTF-8 record workload over the shared ASCII corpus
//! and an additional multi-byte UTF-8 corpus. Each case parses into a reusable
//! UTF-8 record and computes a content checksum over every field.
//!
//! Historical snapshot (recorded when all cases summed field lengths; current
//! cases hash field contents inside the measured loop, and this suite compiles
//! as its own binary, so counts are only comparable within one run of this
//! table and not by subtracting `byte_record`):
//!
//! | Case    |    1 |    10 |    100 |    1000 | Per record |
//! |---------|------|-------|--------|---------|------------|
//! | `slice` | 1170 |  8711 |  83394 |  830785 |        830 |
//! | `push`  | 1882 | 12952 | 102319 |  996820 |        994 |
//! | `io`    | 1683 | 12915 | 103465 | 1015024 |       1013 |
//! | `csv`   | 2774 | 12973 | 114745 | 1133488 |       1132 |
//!
//! # How validation works
//!
//! Two design choices keep UTF-8 validation overhead small in `TextRecord`.
//! The record is filled in place: `TextRecord` wraps the `ByteRecord` the
//! engine parses into, so reading one lays the fields down once and then
//! validates the buffer where it already lies, rather than building a byte
//! record and copying it into a second buffer. And validation takes an
//! all-ASCII fast path, folding the buffer into wide words and testing their
//! high bits together, because the general UTF-8 validator walks a decode
//! state machine a byte at a time and records are short enough that it never
//! reaches its own wide path.
//!
//! Records are usually not all ASCII by luck, so the slow path matters too:
//! it validates the concatenated buffer in a single pass and then confirms
//! each field end lands on a character boundary. That second check is O(1)
//! per field and catches what a single pass cannot — a multi-byte sequence
//! split across two fields reads as valid once the delimiters between them
//! are gone. It is correctness rather than overhead, and the ASCII path skips
//! it only because every position in an ASCII buffer is a boundary.
//!
//! # What the corpus does and does not exercise
//!
//! The `rows_*` cases use the shared ASCII corpus. The `utf8_*` cases use
//! accented Latin, CJK, a four-byte character and a combining character.
//! Each front end reads identical bytes and checks the contents of every field.
//! Because `text_record` and `byte_record` are separate binaries with different
//! timed consumer work (content hashing here versus byte-length summing in
//! `byte_record`), do not subtract their results to isolate validation cost.
//!
//! # What is and is not measured
//!
//! As in `byte_record`: parsers and record buffers are built in `setup` and
//! dropped in `teardown`, so neither allocation nor deallocation is counted.
//! Both sides get a record pre-sized to the corpus, because a reusable record
//! exists precisely so that steady-state reads refill it without allocating.
//!
//! # Fairness
//!
//! `TextRecord` and `csv`'s `StringRecord` are the same idea — an owned record
//! whose fields are known to be UTF-8 — reached the same way, by validating a
//! byte record. Headers are disabled on both sides, the buffer is 8 KiB where
//! one exists, and the checksum is asserted rather than assumed.
//!
//! One difference is worth naming rather than leaving to be discovered: this
//! checks field contents rather than character counts, so a dropped or changed
//! multi-byte character cannot silently pass.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::io::Cursor;
use std::str::from_utf8;

use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, TextRecord};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const TEXT_RECORD: &str = "text_record";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "text records check content instead of byte lengths")]
mod fixture;

use fixture::{BUFFER, FIELDS, ROW_LEN, ROWS_1, ROWS_10, ROWS_100, ROWS_1000, drop_it};

const UTF8_ROW: &str = "Montréal,Québec,4500000,東京,🦀,cafe\u{301}\n";

const fn utf8_corpus<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    let mut at = 0;
    while at < N {
        out[at] = UTF8_ROW.as_bytes()[at % UTF8_ROW.len()];
        at += 1;
    }
    out
}

static UTF8_100: [u8; UTF8_ROW.len() * 100] = utf8_corpus();
static UTF8_1000: [u8; UTF8_ROW.len() * 1000] = utf8_corpus();

fn field_checksum(field: &str) -> u64 {
    field
        .bytes()
        .fold(1_u64, |sum, byte| sum.wrapping_mul(257).wrapping_add(u64::from(byte)))
}

fn check(total: u64, input: &[u8]) -> u64 {
    let row = if input.starts_with(UTF8_ROW.as_bytes()) {
        UTF8_ROW.as_bytes()
    } else {
        fixture::ROW
    };
    let per_row = row[..row.len() - 1].split(|&byte| byte == b',').fold(0_u64, |sum, field| {
        let field = from_utf8(field).unwrap_or_else(|error| panic!("invalid benchmark text: {error}"));
        sum.wrapping_mul(65599).wrapping_add(field_checksum(field))
    });
    assert_eq!(total, per_row.wrapping_mul((input.len() / row.len()) as u64));
    total
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER)
}

/// A record buffer wide enough for the corpus, so no case grows one while
/// being measured.
fn record() -> TextRecord {
    TextRecord::with_capacity(FIELDS, ROW_LEN.max(UTF8_ROW.len()))
}

type SliceState = (SliceReader<'static, Csv>, TextRecord, &'static [u8]);
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, TextRecord, &'static [u8]);
type PushState = (ByteReader<Csv>, TextRecord, &'static [u8]);
type CsvState = (::csv::Reader<Cursor<&'static [u8]>>, ::csv::StringRecord, &'static [u8]);

/// Pre-filled byte records and output storage for the lossy benchmark.
///
/// Holds one [`ByteRecord`] per row, already filled with [`SliceReader`]
/// outside the measured region, so the `lossy` case measures only
/// [`TextRecord::from_byte_record_lossy`] and not the parse that feeds it.
type LossyState = (Vec<ByteRecord>, Vec<TextRecord>, &'static [u8]);

fn slice_state(input: &'static [u8]) -> SliceState {
    let parser = SliceReader::<Csv>::new(black_box(input), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), input)
}

fn io_state(input: &'static [u8]) -> IoState {
    let parser = IoReader::<_, Csv>::new(Cursor::new(black_box(input)), options())
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), input)
}

fn push_state(input: &'static [u8]) -> PushState {
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), input)
}

// The generated benchmark module below takes the `csv` name, so the crate
// itself is reached through an absolute path everywhere in this file.
fn csv_state(input: &'static [u8]) -> CsvState {
    let reader = ::csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(black_box(input)));
    (reader, ::csv::StringRecord::with_capacity(ROW_LEN, FIELDS), input)
}

fn lossy_state(input: &'static [u8]) -> LossyState {
    let mut parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut records = Vec::new();
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let mut record = ByteRecord::with_capacity(FIELDS, ROW_LEN);
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        records.push(record);
    }
    let texts = Vec::with_capacity(records.len());
    (records, texts, input)
}

fn sum(record: &TextRecord) -> u64 {
    let mut total = 0_u64;
    for index in 0..record.len() {
        total = total.wrapping_mul(65599).wrapping_add(field_checksum(
            record.get(index).unwrap_or_else(|| panic!("missing benchmark field")),
        ));
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE, TEXT_RECORD, "slice")]
#[bench::rows_1(args = (ROWS_1), setup = slice_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = slice_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
#[bench::utf8_100(args = (UTF8_100.as_slice()), setup = slice_state, teardown = drop_it)]
#[bench::utf8_1000(args = (UTF8_1000.as_slice()), setup = slice_state, teardown = drop_it)]
fn slice(state: SliceState) -> (u64, SliceReader<'static, Csv>, TextRecord) {
    let (mut parser, mut record, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_text_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, input)), parser, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO, TEXT_RECORD, "io")]
#[bench::rows_1(args = (ROWS_1), setup = io_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = io_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = io_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = io_state, teardown = drop_it)]
#[bench::utf8_100(args = (UTF8_100.as_slice()), setup = io_state, teardown = drop_it)]
#[bench::utf8_1000(args = (UTF8_1000.as_slice()), setup = io_state, teardown = drop_it)]
fn io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, TextRecord) {
    let (mut parser, mut record, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_text_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, input)), parser, record)
}

// `finish` stays inside the measured region because it signals EOF once per
// stream, even for these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH, TEXT_RECORD, "push")]
#[bench::rows_1(args = (ROWS_1), setup = push_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = push_state, teardown = drop_it)]
#[bench::utf8_100(args = (UTF8_100.as_slice()), setup = push_state, teardown = drop_it)]
#[bench::utf8_1000(args = (UTF8_1000.as_slice()), setup = push_state, teardown = drop_it)]
fn push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, TextRecord) {
    let (mut parser, mut record, input) = state;
    let mut total = 0_u64;
    {
        let mut items = parser.push(input).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain(&mut tail, &mut record));
    (black_box(check(total, input)), tail, record)
}

fn drain<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>, record: &mut TextRecord) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_text_record_into(record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(record));
    }
    total
}

// The `csv` crate reading the same bytes into its own reusable `StringRecord`.
#[apply(benchmark!)]
#[metabench::benchmark(CSV, TEXT_RECORD, "csv")]
#[bench::rows_1(args = (ROWS_1), setup = csv_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = csv_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = csv_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = csv_state, teardown = drop_it)]
#[bench::utf8_100(args = (UTF8_100.as_slice()), setup = csv_state, teardown = drop_it)]
#[bench::utf8_1000(args = (UTF8_1000.as_slice()), setup = csv_state, teardown = drop_it)]
fn csv(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::StringRecord) {
    let (mut reader, mut record, input) = state;
    let mut total = 0_u64;
    while reader
        .read_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let row_total = record
            .iter()
            .fold(0_u64, |sum, field| sum.wrapping_mul(65599).wrapping_add(field_checksum(field)));
        total = total.wrapping_add(row_total);
    }
    (black_box(check(total, input)), reader, record)
}

// Lossily converting an already-built `ByteRecord` to `TextRecord` over
// valid UTF-8 corpora (ASCII in `rows_*` and multi-byte UTF-8 in `utf8_*`).
// This exercises the all-valid fast path: one whole-buffer validation plus an
// O(1) char-boundary check per field end, instead of one `str::from_utf8`
// call per field.
//
// Each row's `ByteRecord` is consumed by the call and cannot be reused across
// iterations, so — unlike `slice`, `io`, `push` and `csv` above — this case
// cannot refill one buffer in a loop. `setup` instead hands over one
// already-filled `ByteRecord` per row, built outside the measured region, so
// only the conversion itself is charged.
#[apply(benchmark!)]
#[metabench::benchmark(LOSSY, TEXT_RECORD, "lossy")]
#[bench::rows_1(args = (ROWS_1), setup = lossy_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = lossy_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = lossy_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = lossy_state, teardown = drop_it)]
#[bench::utf8_100(args = (UTF8_100.as_slice()), setup = lossy_state, teardown = drop_it)]
#[bench::utf8_1000(args = (UTF8_1000.as_slice()), setup = lossy_state, teardown = drop_it)]
fn lossy(state: LossyState) -> (u64, Vec<ByteRecord>, Vec<TextRecord>) {
    let (mut records, mut texts, input) = state;
    let mut total = 0_u64;
    #[expect(clippy::iter_with_drain, reason = "retain both vector buffers until unmeasured teardown")]
    for record in records.drain(..) {
        let text = TextRecord::from_byte_record_lossy(record).expect("benchmark record fits");
        total = total.wrapping_add(sum(&text));
        texts.push(text);
    }
    (black_box(check(total, input)), records, texts)
}

#[apply(benchmark!)]
#[metabench::benchmark(TRY_FROM_REF, TEXT_RECORD, "try_from_ref")]
#[bench::rows_100(args = (ROWS_100), setup = lossy_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = lossy_state, teardown = drop_it)]
#[bench::utf8_1000(args = (UTF8_1000.as_slice()), setup = lossy_state, teardown = drop_it)]
fn try_from_ref(state: LossyState) -> (u64, Vec<ByteRecord>, Vec<TextRecord>) {
    let (records, mut texts, input) = state;
    let mut total = 0_u64;
    for record in &records {
        let text = TextRecord::try_from(record).unwrap_or_else(|error| panic!("benchmark conversion failed: {error}"));
        total = total.wrapping_add(sum(&text));
        texts.push(text);
    }
    (black_box(check(total, input)), records, texts)
}

suite!(SLICE, IO, PUSH, CSV, LOSSY, TRY_FROM_REF);
