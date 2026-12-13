// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The buffered owned-byte customer comparison in a dedicated binary.
//!
//! This pair stays isolated because adding unrelated matrix call sites changes
//! LLVM's inlining choices by about 65 instructions per record even though the
//! parser source is unchanged. The coseva case uses the fused
//! [`IoReader::read_byte_record_into`] API, the direct counterpart to
//! `csv::Reader::read_byte_record`. Report ratios compare only this matched
//! same-binary pair (`byte_record_io` vs `byte_record_csv`); see
//! [`docs/PERF.md`](../../docs/PERF.md) for the current customer matrix.
//!
//! # Historical development experiment (not the `PERF.md` baseline)
//!
//! On a clean `x86_64` Rust 1.100.1 build isolating the 64-byte quoted-probe
//! gate with counted parsing disabled in both controls, the prose document
//! dropped from 1,253,642 to 1,242,875 instructions (a prefix without a line
//! feed bypasses the capped structural parser and uses the existing prefix
//! parser). Enabling the counted long-record path lowered that experimental
//! total further to 1,023,510 instructions with identical corpus checksums.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::io::Cursor;

use coseva::ByteRecord;
use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::IoReader;
use csv::{Reader, ReaderBuilder};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const MATRIX_BYTE_RECORD_IO: &str = "matrix_byte_record_io";

#[path = "documents.rs"]
mod documents;

use documents::{Document, check, document};

const BUFFER: usize = 8 * 1024;

type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, &'static Document);
type CsvState = (Reader<Cursor<&'static [u8]>>, &'static Document);

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(BUFFER)
}

fn drop_it<T>(value: T) {
    drop(value);
}

fn io_state(name: &'static str) -> IoState {
    let document = document(name);
    let parser = IoReader::<_, Csv>::new(Cursor::new(&*document.bytes), options())
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, document)
}

fn csv_state(name: &'static str) -> CsvState {
    let document = document(name);
    let reader = ReaderBuilder::new()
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

fn sum(record: &ByteRecord) -> u64 {
    let mut total = 0_u64;
    for field in record {
        total = total.wrapping_add(field.len() as u64);
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_RECORD_IO, MATRIX_BYTE_RECORD_IO, "byte_record_io")]
#[bench::metrics(args = ("metrics"), setup = io_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = io_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = io_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = io_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = io_state, teardown = drop_it)]
fn byte_record_io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord) {
    let (mut parser, document) = state;
    let mut record = ByteRecord::new();
    let mut total = 0_u64;
    while bail!(parser.read_byte_record_into(&mut record)) {
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, document)), parser, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_RECORD_CSV, MATRIX_BYTE_RECORD_IO, "byte_record_csv")]
#[bench::metrics(args = ("metrics"), setup = csv_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = csv_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = csv_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = csv_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = csv_state, teardown = drop_it)]
fn byte_record_csv(state: CsvState) -> (u64, Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord) {
    let (mut reader, document) = state;
    let mut record = ::csv::ByteRecord::new();
    let mut total = 0_u64;
    while bail!(reader.read_byte_record(&mut record)) {
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    (black_box(check(total, document)), reader, record)
}

suite!(BYTE_RECORD_IO, BYTE_RECORD_CSV);
