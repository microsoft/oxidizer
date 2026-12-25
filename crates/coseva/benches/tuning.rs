// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! On-demand sweeps of the real parser and search thresholds.
//!
//! Build with `benchmarking` and set exactly one `COSEVA_TUNE_*` environment
//! variable per comparison. Each override is compile-time, range-checked and
//! absent from non-benchmarking builds. Input-size cases are workloads, not
//! substitute threshold values. Keep the revision, profile, features and host
//! fixed across the default/lower/higher builds.
//!
//! Sweep table (`environment suffix: lower/default/higher; benchmark filter`):
//! ```text
//! DEFAULT_BORROWED_PROBE:    32/64/128;       borrowed_probe
//! BORROWED_QUOTE_RUN:        8/16/32;         quote_run
//! FUSED_SCAN_LIMIT:          48/96/192;       fused_seek
//! NEAR_PROBE_BYTES:          8/16/32;         near_search
//! TWO_WAY_MIN_NEEDLE_BYTES:  4/8/16;          two_way
//! MAX_BATCHED_RECORD:        2048/4096/8192;   batched_record
//! WIDE_RECORD_FIELDS:        8/16/32;         wide_owned
//! RECLAIM_FLOOR:             4096/8192/16384;  reclaim
//! RECLAIM_EXCESS_FACTOR:     2/4/8;           reclaim
//! ```
//!
//! For example, with all other overrides unset:
//! ```sh
//! for value in 48 96 192; do
//!   COSEVA_TUNE_FUSED_SCAN_LIMIT=$value CARGO_BUILD_JOBS=2 \
//!     CARGO_TARGET_DIR="$PWD/target" \
//!     cargo bench -p coseva --profile dependent --features benchmarking \
//!     --bench tuning -- --gungraun --no-baseline \
//!     --output "$PWD/target/perf-report/tuning/FUSED_SCAN_LIMIT-$value" \
//!     '--gungraun-arg=*__metabench_benchmark_*_fused_seek::*'
//! done
//! ```
//! Require Valgrind and a `gungraun-runner` matching the dependency in `PATH`.
//!
//! Repeat with `--criterion` for native latency, and `--allocations` for
//! reclaim's allocation/retention tradeoff. Callgrind instructions are not
//! native timing. The sweep validates behavior and exposes the crossover; it
//! does not assert that every current default wins every workload.

#![expect(clippy::panic, reason = "invalid fixtures and overrides must fail loudly")]

use std::hint::black_box;

use coseva::config::{FormatOptions, Headers, Limits, ParseOptions};
use coseva::format::{Csv, Dynamic};
use coseva::stream::adapters::SliceReader;
use coseva::{ByteRecord, Predicate};
use coseva_unsafe::reclaim::{EXCESS_FACTOR, FLOOR};
use coseva_unsafe::search::{Literal, find_literal, find3_near};
use coseva_unsafe::storage::RecordStorage;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const TUNING: &str = "tuning";
const ROWS: usize = 96;

fn drop_it<T>(value: T) {
    drop(value);
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn checksum(index: usize, field: &[u8]) -> u64 {
    field.iter().enumerate().fold(0, |sum, (offset, byte)| {
        sum.wrapping_add((index as u64 + 1) * (offset as u64 + 1) * u64::from(*byte))
    })
}

struct Document {
    bytes: Vec<u8>,
    expected: u64,
    rows: usize,
    fields: usize,
}

fn plain_document(length: usize, fields: usize, rows: usize, delimiter: u8) -> Document {
    assert!(length >= fields * 2);
    let mut row = vec![b'x'; length - fields * 2 + 1];
    let mut expected = checksum(0, &row);
    for column in 1..fields {
        row.push(delimiter);
        row.push(b'x');
        expected = expected.wrapping_add(checksum(column, b"x"));
    }
    row.push(b'\n');
    assert_eq!(row.len(), length);
    Document {
        bytes: row.repeat(rows),
        expected: expected * rows as u64,
        rows,
        fields,
    }
}

fn single_document(length: usize) -> Document {
    plain_document(length, 16, 1, b',')
}

fn batch_document(length: usize) -> Document {
    plain_document(length, 16, ROWS, b',')
}

fn borrowed_document(input: &Document) -> u64 {
    let mut total = 0_u64;
    for _ in 0..if input.rows == 1 { ROWS } else { 1 } {
        let mut parser = SliceReader::<Csv>::new(&input.bytes, options()).unwrap_or_else(|error| panic!("invalid parser config: {error}"));
        let (mut sum, mut rows, mut fields) = (0_u64, 0, 0);
        while let Some(mut line) = parser.next_line().expect("next line") {
            let record = line.record().expect("record");
            for index in 0..record.len() {
                sum = sum.wrapping_add(checksum(index, record.get(index).expect("field")));
            }
            rows += 1;
            fields += record.len();
        }
        assert_eq!((sum, rows, fields), (input.expected, input.rows, input.rows * input.fields));
        total = total.wrapping_add(sum);
    }
    total
}

#[apply(benchmark_large!)]
#[metabench::benchmark(BORROWED_PROBE, TUNING, "borrowed_probe")]
#[bench::bytes_32(args = (32), setup = single_document, teardown = drop_it)]
#[bench::bytes_64(args = (64), setup = single_document, teardown = drop_it)]
#[bench::bytes_128(args = (128), setup = single_document, teardown = drop_it)]
fn borrowed_probe(input: Document) -> (u64, Document) {
    black_box((borrowed_document(&input), input))
}

fn quote_document(period: usize) -> Document {
    let mut input = plain_document(128, 16, 1, b',');
    let row = input.bytes;
    input.bytes = Vec::new();
    input.rows = ROWS * 4;
    for index in 0..input.rows {
        if index % period == 0 {
            input.bytes.extend_from_slice(b"\"");
            input.bytes.extend_from_slice(&row[..row.len() - 31]);
            input.bytes.extend_from_slice(b"\"");
            input.bytes.extend_from_slice(&row[row.len() - 31..]);
        } else {
            input.bytes.extend_from_slice(&row);
        }
    }
    input.expected *= input.rows as u64;
    input
}

#[apply(benchmark_large!)]
#[metabench::benchmark(QUOTE_RUN, TUNING, "quote_run")]
#[bench::period_8(args = (8), setup = quote_document, teardown = drop_it)]
#[bench::period_16(args = (16), setup = quote_document, teardown = drop_it)]
#[bench::period_32(args = (32), setup = quote_document, teardown = drop_it)]
fn quote_run(input: Document) -> (u64, Document) {
    black_box((borrowed_document(&input), input))
}

fn seek_document(length: usize) -> Document {
    let mut bytes = Vec::new();
    let filler = vec![b'x'; length - b"Austin,\n".len()];
    let expected_row = checksum(0, b"Boston") + checksum(1, &filler);
    for _ in 0..ROWS {
        for city in [b"Austin", b"Boston"] {
            bytes.extend_from_slice(city);
            bytes.push(b',');
            bytes.extend_from_slice(&filler);
            bytes.push(b'\n');
        }
    }
    Document {
        bytes,
        expected: expected_row * ROWS as u64,
        rows: ROWS,
        fields: 2,
    }
}

#[apply(benchmark_large!)]
#[metabench::benchmark(FUSED_SEEK, TUNING, "fused_seek")]
#[bench::span_48(args = (48), setup = seek_document, teardown = drop_it)]
#[bench::span_96(args = (96), setup = seek_document, teardown = drop_it)]
#[bench::span_192(args = (192), setup = seek_document, teardown = drop_it)]
fn fused_seek(input: Document) -> (u64, Document) {
    let predicate = Predicate::equals(0, b"Boston");
    let mut parser = SliceReader::<Csv>::new(&input.bytes, options()).expect("parser");
    let (mut sum, mut rows) = (0_u64, 0);
    while let Some(mut line) = parser.next_matching_line(&predicate).expect("filter") {
        let record = line.record().expect("record");
        assert_eq!(record.len(), input.fields);
        for index in 0..record.len() {
            sum = sum.wrapping_add(checksum(index, record.get(index).expect("field")));
        }
        rows += 1;
    }
    assert_eq!((sum, rows), (input.expected, input.rows));
    black_box((sum, input))
}

fn near_input(offset: usize) -> (Vec<u8>, Option<usize>) {
    let mut bytes = vec![b'x'; 256];
    let expected = (offset < bytes.len()).then(|| {
        bytes[offset] = b',';
        offset
    });
    (bytes, expected)
}

#[apply(benchmark!)]
#[metabench::benchmark(NEAR_SEARCH, TUNING, "near_search")]
#[bench::offset_8(args = (8), setup = near_input, teardown = drop_it)]
#[bench::offset_16(args = (16), setup = near_input, teardown = drop_it)]
#[bench::offset_32(args = (32), setup = near_input, teardown = drop_it)]
#[bench::absent(args = (256), setup = near_input, teardown = drop_it)]
fn near_search(input: (Vec<u8>, Option<usize>)) -> (usize, Vec<u8>) {
    let (bytes, expected) = input;
    let mut sum = 0;
    for _ in 0..ROWS {
        let found = find3_near(b',', b'"', b'\n', black_box(&bytes));
        assert_eq!(found, expected);
        sum += found.unwrap_or(bytes.len());
    }
    black_box((sum, bytes))
}

type SearchInput = (Vec<u8>, Literal, Vec<(Vec<u8>, Option<usize>)>);

fn search_input(length: usize) -> SearchInput {
    let mut needle = vec![b'a'; length];
    needle[length / 2] = b'b';
    let cached = Literal::new(needle.clone().into_boxed_slice());
    let mut inputs = Vec::new();
    for offset in [0, 63, 512 - length, 512] {
        let mut haystack = vec![b'a'; 512];
        if offset < haystack.len() {
            haystack[offset..offset + length].copy_from_slice(&needle);
        }
        let expected = haystack.windows(length).position(|candidate| candidate == needle);
        inputs.push((haystack, expected));
    }
    (needle, cached, inputs)
}

#[apply(benchmark!)]
#[metabench::benchmark(TWO_WAY, TUNING, "two_way")]
#[bench::needle_4(args = (4), setup = search_input, teardown = drop_it)]
#[bench::needle_8(args = (8), setup = search_input, teardown = drop_it)]
#[bench::needle_16(args = (16), setup = search_input, teardown = drop_it)]
fn two_way(input: SearchInput) -> (usize, SearchInput) {
    let (needle, cached, inputs) = &input;
    let mut sum = 0;
    for _ in 0..ROWS {
        for (haystack, expected) in inputs {
            let found = find_literal(needle, black_box(haystack));
            let prepared = cached.find(black_box(haystack));
            assert_eq!((found, prepared), (*expected, *expected));
            sum += found.unwrap_or(haystack.len());
        }
    }
    black_box((sum, input))
}

#[apply(benchmark_large!)]
#[metabench::benchmark(BATCHED_RECORD, TUNING, "batched_record")]
#[bench::bytes_2048(args = (2048), setup = batch_document, teardown = drop_it)]
#[bench::bytes_4096(args = (4096), setup = batch_document, teardown = drop_it)]
#[bench::bytes_8192(args = (8192), setup = batch_document, teardown = drop_it)]
fn batched_record(input: Document) -> (u64, Document) {
    black_box((borrowed_document(&input), input))
}

fn wide_document(fields: usize) -> (Document, ByteRecord) {
    (
        plain_document(fields * 3, fields, ROWS, b'^'),
        ByteRecord::with_capacity(fields, fields * 3),
    )
}

#[apply(benchmark_large!)]
#[metabench::benchmark(WIDE_OWNED, TUNING, "wide_owned")]
#[bench::fields_8(args = (8), setup = wide_document, teardown = drop_it)]
#[bench::fields_16(args = (16), setup = wide_document, teardown = drop_it)]
#[bench::fields_32(args = (32), setup = wide_document, teardown = drop_it)]
fn wide_owned(state: (Document, ByteRecord)) -> (u64, Document, ByteRecord) {
    let (input, mut record) = state;
    // An unsupported packed-kernel delimiter makes this exercise the owned
    // field-copy dispatch, rather than bypass it in the specialized CSV kernel.
    let mut parser = SliceReader::<Dynamic>::with_options(
        &input.bytes,
        FormatOptions::CSV.delimiter(b'^'),
        options().limits(Limits::new(4096, 4096, 128)),
    )
    .expect("parser");
    let (mut sum, mut rows) = (0_u64, 0);
    while let Some(mut line) = parser.next_line().expect("line") {
        line.read_byte_record_into(&mut record).expect("owned record");
        assert_eq!(record.len(), input.fields);
        for index in 0..record.len() {
            sum = sum.wrapping_add(checksum(index, record.get(index).expect("field")));
        }
        rows += 1;
    }
    assert_eq!((sum, rows), (input.expected, input.rows));
    black_box((sum, input, record))
}

fn reclaim_input(capacity: usize) -> Vec<RecordStorage> {
    (0..32)
        .map(|_| {
            let mut record = RecordStorage::with_capacity(1, capacity);
            record.push_field(b"retained payload", usize::MAX >> 1);
            record
        })
        .collect()
}

#[apply(benchmark_large!)]
#[metabench::benchmark(RECLAIM, TUNING, "reclaim")]
#[bench::capacity_16383(args = (16383), setup = reclaim_input, teardown = drop_it)]
#[bench::capacity_16385(args = (16385), setup = reclaim_input, teardown = drop_it)]
#[bench::capacity_32767(args = (32767), setup = reclaim_input, teardown = drop_it)]
#[bench::capacity_32769(args = (32769), setup = reclaim_input, teardown = drop_it)]
#[bench::capacity_65535(args = (65535), setup = reclaim_input, teardown = drop_it)]
#[bench::capacity_65537(args = (65537), setup = reclaim_input, teardown = drop_it)]
fn reclaim(mut records: Vec<RecordStorage>) -> (usize, Vec<RecordStorage>) {
    let mut retained = 0;
    for record in &mut records {
        let before = record.byte_capacity();
        record.reclaim();
        assert_eq!(record.get(0), Some(&b"retained payload"[..]));
        let expected = if before > FLOOR * EXCESS_FACTOR { FLOOR } else { before };
        assert_eq!(record.byte_capacity(), expected);
        retained += record.byte_capacity();
    }
    black_box((retained, records))
}

suite!(
    BORROWED_PROBE,
    QUOTE_RUN,
    FUSED_SEEK,
    NEAR_SEARCH,
    TWO_WAY,
    BATCHED_RECORD,
    WIDE_OWNED,
    RECLAIM
);
