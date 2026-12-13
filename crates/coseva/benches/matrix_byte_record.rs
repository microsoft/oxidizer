// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The slice and push owned-byte rows of the customer matrix.
//!
//! The buffered comparison is isolated further in `matrix_byte_record_io.rs`
//! because its code generation is particularly sensitive to unrelated call
//! sites.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;

use coseva::ByteRecord;
use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use coseva::stream::{ByteReader, ReaderItems};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const MATRIX_BYTE_RECORD: &str = "matrix_byte_record";

#[path = "documents.rs"]
mod documents;

use documents::{Document, check, document};

const BUFFER: usize = 8 * 1024;

type SliceState = (SliceReader<'static, Csv>, &'static Document);
type PushState = (ByteReader<Csv>, &'static Document);

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(BUFFER)
}

fn drop_it<T>(value: T) {
    drop(value);
}

fn slice_state(name: &'static str) -> SliceState {
    let document = document(name);
    let parser = SliceReader::<Csv>::new(&document.bytes, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, document)
}

fn push_state(name: &'static str) -> PushState {
    let document = document(name);
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, document)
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
#[metabench::benchmark(BYTE_RECORD_SLICE, MATRIX_BYTE_RECORD, "byte_record_slice")]
#[bench::metrics(args = ("metrics"), setup = slice_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = slice_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = slice_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = slice_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = slice_state, teardown = drop_it)]
#[bench::utf8(args = ("utf8"), setup = slice_state, teardown = drop_it)]
fn byte_record_slice(state: SliceState) -> (u64, SliceReader<'static, Csv>, ByteRecord) {
    let (mut parser, document) = state;
    let mut record = ByteRecord::new();
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        bail!(line.read_byte_record_into(&mut record));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, document)), parser, record)
}

fn drain<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>, record: &mut ByteRecord) -> u64 {
    let mut total = 0_u64;
    while bail!(items.read_byte_record_into(record)) {
        total = total.wrapping_add(sum(record));
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_RECORD_PUSH, MATRIX_BYTE_RECORD, "byte_record_push")]
#[bench::metrics(args = ("metrics"), setup = push_state, teardown = drop_it)]
#[bench::wide(args = ("wide"), setup = push_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = push_state, teardown = drop_it)]
#[bench::prose(args = ("prose"), setup = push_state, teardown = drop_it)]
#[bench::spreadsheet(args = ("spreadsheet"), setup = push_state, teardown = drop_it)]
#[bench::utf8(args = ("utf8"), setup = push_state, teardown = drop_it)]
fn byte_record_push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ByteRecord) {
    let (mut parser, document) = state;
    let mut record = ByteRecord::new();
    let input = &*document.bytes;
    let mut total = 0_u64;
    for chunk in input.chunks(BUFFER) {
        let mut items = bail!(parser.push(chunk));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = bail!(parser.finish());
    total = total.wrapping_add(drain(&mut tail, &mut record));
    (black_box(check(total, document)), tail, record)
}

suite!(BYTE_RECORD_SLICE, BYTE_RECORD_PUSH);
