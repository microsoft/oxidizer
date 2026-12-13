// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reading records into a reusable owned [`ByteRecord`], next to the `csv` crate.
//!
//! This is the owned-record end-to-end workload corresponding to the same plain
//! corpus used in `read_record`. Every case refills one record buffer per
//! iteration and walks its fields, so the field bytes are copied out of the
//! input in all four rows and the within-table comparison is like for like.
//!
//! Historical snapshot (recorded before retiring the intermediate 10-row point):
//!
//! | Case    |    1 |    10 |    100 |   1000 | Per record |
//! |---------|------|-------|--------|--------|------------|
//! | `slice` | 1131 |  8321 |  79494 | 791785 |        791 |
//! | `push`  | 1845 | 12582 |  98619 | 959820 |        957 |
//! | `io`    | 1646 | 12545 |  99765 | 978024 |        976 |
//! | `csv`   | 2686 | 12372 | 109014 | 1076471 |      1075 |
//!
//! Current runs retain `rows_1` to capture fixed startup overhead alongside
//! `rows_100` and `rows_1000` for steady-state per-record differencing.
//!
//! Every coseva front end is ahead of `csv` within this table: 791 against 1075
//! for `slice`, and 957 and 976 for `push` and `io`, which are the front ends
//! that buffer the way `csv` does and so are its closer peers.
//!
//! Because `byte_record` and `read_record` are compiled as separate binaries,
//! do not subtract counts across the two files to isolate the cost of record
//! ownership; optimizer inlining choices depend on the whole binary. For a
//! controlled comparison between borrowed and owned slice parsing measured in
//! the same suite, see the matrix tables in `docs/PERF.md`.
//!
//! Both sides hand back an owned record, both copy the field bytes into it, and
//! with the record pre-sized neither allocates in steady state.
//!
//! What differs is where the copy lives. `csv_core` is a byte-at-a-time state
//! machine that writes each byte into the caller's buffer as it classifies it,
//! so its copy is spread through its parsing loop and never appears as a symbol
//! of its own. coseva recognizes a field as a contiguous run and copies it in
//! one go, which is why `__memcpy_avx_unaligned_erms` shows up in this profile
//! at 86 instructions per record against `csv`'s 5. The work is the same; only
//! its attribution differs.
//!
//! That 86 is also a number to interpret cautiously. Valgrind charges an ERMS
//! copy one instruction per byte where the hardware moves thirty-two at a time,
//! so coseva's copy is overstated here while `csv`'s per-byte writes are
//! charged at something much closer to their true cost.
//!
//! # Why `csv` and not `csv-core`
//!
//! `read_record` compares against `csv-core`, which is the right peer for a
//! borrowed record: it is a raw state machine with no allocation and no record
//! type. It is the wrong peer for an owned one, and it is the wrong peer for
//! `IoReader` in particular, which reads from a source and owns a window.
//! Comparing a buffered reader against a state machine that never reads
//! anything measures the buffering, not the parsing.
//!
//! The `csv` crate is the honest comparison for this shape. It buffers, it
//! reads, it hands back an owned `ByteRecord`, and it is what a caller reaching
//! for a CSV crate actually reaches for. That is why `io` appears in this table
//! and not in `read_record`'s.
//!
//! # What is and is not measured
//!
//! Constructing a parser allocates its buffers and resolves its dialect, and
//! dropping one frees them. Neither is per-record work, so `setup` builds the
//! parser before Callgrind starts counting and the benchmark hands it back for
//! `teardown` to drop after counting stops.
//!
//! The record buffer is allocated in `setup` too, on both sides and to the same
//! field and byte capacity. This is the point of a reusable record: the whole
//! design is that steady-state reads refill it in place without allocating, so
//! charging one case for an allocation the other made earlier would measure the
//! fixture rather than the parser. What remains inside the measured region is
//! reading the records, copying their fields, and walking them.
//!
//! # Fairness
//!
//! All four cases read the same `static` corpus with the same dialect, headers
//! disabled, an 8 KiB buffer where a buffer exists, and return the same
//! checksum, which is asserted rather than assumed. The two slice-fed cases
//! (`slice`, `push`) are handed bytes that are already in memory, so they do no
//! I/O at all; `io` and `csv` both read through a `Cursor` over the same bytes.
//! A `Cursor` read is close to free, so this isolates the buffering machinery
//! rather than any real device.
//!
//! The counts here are Callgrind instructions, which cannot see memory traffic.
//! Copying a field into an owned record is exactly the kind of work that costs
//! bandwidth rather than instructions, so read this table as a comparison
//! between cases doing the same copying, not as a measure of what copying costs.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::io::Cursor;

use coseva::config::{FormatOptions, Headers, Limits, ParseOptions};
use coseva::format::{Csv, Dynamic};
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, ErrorKind};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const BYTE_RECORD: &str = "byte_record";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "ROWS_10 is retained in fixture.rs for other suites")]
mod fixture;

use fixture::{BUFFER, FIELDS, ROW_LEN, ROWS_1, ROWS_100, ROWS_1000, check, drop_it};

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER)
}

/// A record buffer wide enough for the corpus, so no case grows one while
/// being measured.
fn record() -> ByteRecord {
    ByteRecord::with_capacity(FIELDS, ROW_LEN)
}

type SliceState = (SliceReader<'static, Csv>, ByteRecord, &'static [u8]);
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord, &'static [u8]);
type PushState = (ByteReader<Csv>, ByteRecord, &'static [u8]);
type CsvState = (::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, &'static [u8]);

fn slice_state(input: &'static [u8]) -> SliceState {
    let parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), input)
}

fn io_state(input: &'static [u8]) -> IoState {
    let parser = IoReader::<_, Csv>::new(Cursor::new(input), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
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
        .from_reader(Cursor::new(input));
    (reader, ::csv::ByteRecord::with_capacity(ROW_LEN, FIELDS), input)
}

fn sum(record: &ByteRecord) -> u64 {
    let mut total = 0_u64;
    for index in 0..record.len() {
        total = total.wrapping_add(record.get(index).map_or(0, <[u8]>::len) as u64);
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE, BYTE_RECORD, "slice")]
#[bench::rows_1(args = (ROWS_1), setup = slice_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice(state: SliceState) -> (u64, SliceReader<'static, Csv>, ByteRecord) {
    let (mut parser, mut record, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, input)), parser, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO, BYTE_RECORD, "io")]
#[bench::rows_1(args = (ROWS_1), setup = io_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = io_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = io_state, teardown = drop_it)]
fn io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord) {
    let (mut parser, mut record, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, input)), parser, record)
}

// `finish` stays inside the measured region because it signals EOF once per
// stream, even for these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH, BYTE_RECORD, "push")]
#[bench::rows_1(args = (ROWS_1), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = push_state, teardown = drop_it)]
fn push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ByteRecord) {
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

fn drain<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>, record: &mut ByteRecord) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(record));
    }
    total
}

// The `csv` crate reading the same bytes into its own reusable `ByteRecord`.
#[apply(benchmark!)]
#[metabench::benchmark(CSV, BYTE_RECORD, "csv")]
#[bench::rows_1(args = (ROWS_1), setup = csv_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = csv_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = csv_state, teardown = drop_it)]
fn csv(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord) {
    let (mut reader, mut record, input) = state;
    let mut total = 0_u64;
    while reader
        .read_byte_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    (black_box(check(total, input)), reader, record)
}

type MaxFieldsRejectState = (Vec<u8>, ByteRecord, bool);

fn max_fields_reject_state(backslash: bool) -> MaxFieldsRejectState {
    let max_fields = Limits::DEFAULT.max_fields;
    let mut input = Vec::with_capacity(max_fields + 65_544);
    input.extend_from_slice(b"\"a\"");
    input.resize(input.len() + max_fields, b',');
    input.push(b'"');
    input.resize(input.len() + 65_536, b'x');
    input.extend_from_slice(b"\"\n");
    (input, ByteRecord::with_capacity(max_fields, 64), backslash)
}

#[apply(benchmark!)]
#[metabench::benchmark(MAX_FIELDS_REJECT, BYTE_RECORD, "max_fields_reject")]
#[bench::backslash_csv_64k(args = (true), setup = max_fields_reject_state, teardown = drop_it)]
#[bench::csv_quoted_64k(args = (false), setup = max_fields_reject_state, teardown = drop_it)]
fn max_fields_reject(state: MaxFieldsRejectState) -> (usize, Vec<u8>, ByteRecord) {
    let (input, mut record, backslash) = state;
    let format = if backslash {
        FormatOptions::BACKSLASH_CSV
    } else {
        FormatOptions::CSV
    };
    let mut parser = SliceReader::<Dynamic>::with_options(black_box(&input), format, options())
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .unwrap_or_else(|| panic!("missing benchmark line"));
    let error = line
        .read_byte_record_into(&mut record)
        .expect_err("oversized field count must fail");
    assert_eq!(
        error.kind(),
        ErrorKind::TooManyFields {
            limit: Limits::DEFAULT.max_fields
        }
    );
    (black_box(record.byte_capacity()), input, record)
}

static SHORT_CSV_ROW: &[u8] = b"a,bb,ccc,dd\n";
static SHORT_CARET_ROW: &[u8] = b"a^bb^ccc^dd\n";

fn short_slice_state(delimiter: u8) -> (&'static [u8], ByteRecord, u8) {
    let input = if delimiter == b',' { SHORT_CSV_ROW } else { SHORT_CARET_ROW };
    (input, ByteRecord::with_capacity(32, 32), delimiter)
}

#[apply(benchmark!)]
#[metabench::benchmark(SHORT_SLICE, BYTE_RECORD, "short_slice")]
#[bench::csv_12b(args = (b','), setup = short_slice_state, teardown = drop_it)]
#[bench::caret_12b(args = (b'^'), setup = short_slice_state, teardown = drop_it)]
fn short_slice(state: (&'static [u8], ByteRecord, u8)) -> (u64, ByteRecord) {
    let (input, mut record, delimiter) = state;
    let format = FormatOptions::CSV.delimiter(delimiter);
    let mut total = 0_u64;
    for _ in 0..1_000 {
        let mut parser = SliceReader::<Dynamic>::with_options(black_box(input), format, options())
            .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
        while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
            line.read_byte_record_into(&mut record)
                .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
            total = total.wrapping_add(sum(&record));
        }
    }
    assert_eq!(total, 8_000);
    (black_box(total), record)
}

suite!(SLICE, IO, PUSH, CSV, MAX_FIELDS_REJECT, SHORT_SLICE);
