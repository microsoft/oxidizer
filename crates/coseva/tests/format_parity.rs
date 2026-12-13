// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Selected static-format entry points must remain available alongside the
//! dynamic default.
//!
//! The format type parameter defaults to `Dynamic`, so an inherent `impl`
//! written against `IoReader<R>` or `SliceReader<'a>` silently attaches only
//! to the dynamic instantiation. These tests exercise owned-record iterators,
//! rewind, path opening, and header access through `Csv` so a regression to
//! dynamic-only inherent methods fails to compile.

#![expect(clippy::expect_used, reason = "a test asserts by panicking")]

use std::io::Cursor;

use coseva::config::{FormatOptions, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::{ByteRecord, Error};
use coseva_macros::CsvDecode;

mod common;

#[derive(Debug, CsvDecode)]
struct Row {
    name: String,
    size: u32,
}

const DATA: &[u8] = b"name,size\nalpha,1\nbeta,2\n";

fn options() -> ParseOptions {
    ParseOptions::new()
}

fn checked_rows(rows: impl Iterator<Item = Result<ByteRecord, Error>>) -> Vec<ByteRecord> {
    let rows = rows.collect::<Result<Vec<_>, _>>().expect("valid rows");
    assert_eq!(
        rows.iter().map(|row| row.iter().collect::<Vec<_>>()).collect::<Vec<_>>(),
        [vec![b"alpha".as_slice(), b"1"], vec![b"beta".as_slice(), b"2"],],
    );
    rows
}

/// `byte_records` must be available on a static `SliceReader`.
#[test]
fn slice_parser_byte_records_work_for_a_static_format() {
    let mut parser = SliceReader::<Csv>::new(DATA, options()).expect("parser");
    checked_rows(parser.byte_records());
}

/// `text_records` must be available on a static `SliceReader`.
#[test]
fn slice_parser_text_records_work_for_a_static_format() {
    let mut parser = SliceReader::<Csv>::new(DATA, options()).expect("parser");
    checked_rows(parser.text_records().map(|row| row.map(ByteRecord::from)));
}

/// `decoded_records` must be available on a static `SliceReader`.
#[test]
fn slice_parser_decoded_records_work_for_a_static_format() {
    let mut parser = SliceReader::<Csv>::new(DATA, options()).expect("parser");
    let decoded: Vec<Row> = parser.decoded_records::<Row>().collect::<Result<_, _>>().expect("decode");
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[1].name, "beta");
    assert_eq!(decoded[1].size, 2);
}

/// `byte_records` must be available on a static `IoReader`.
#[test]
fn io_parser_byte_records_work_for_a_static_format() {
    let mut parser = IoReader::<_, Csv>::new(Cursor::new(DATA.to_vec()), options()).expect("parser");
    checked_rows(parser.byte_records());
}

/// `text_records` must be available on a static `IoReader`.
#[test]
fn io_parser_text_records_work_for_a_static_format() {
    let mut parser = IoReader::<_, Csv>::new(Cursor::new(DATA.to_vec()), options()).expect("parser");
    checked_rows(parser.text_records().map(|row| row.map(ByteRecord::from)));
}

/// Rewinding is a `Seek` feature, not a dynamic-format feature.
#[test]
fn io_parser_rewind_works_for_a_static_format() {
    let mut parser = IoReader::<_, Csv>::new(Cursor::new(DATA.to_vec()), options()).expect("parser");
    let first = checked_rows(parser.byte_records());
    parser.rewind().expect("rewind");
    let second = checked_rows(parser.byte_records());
    assert_eq!(first, second, "a rewound static parser reread a different document");
}

/// Opening a path must not force the dynamic format.
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn io_parser_path_works_for_a_static_format() {
    let path = common::temp_file("format-parity");
    std::fs::write(path.path(), DATA).expect("write");

    let mut parser = IoReader::<_, Csv>::new_path(path.path(), options()).expect("parser");
    let statik = checked_rows(parser.byte_records());

    let mut parser = IoReader::from_path(path.path(), FormatOptions::CSV, options()).expect("parser");
    let dynamic = checked_rows(parser.byte_records());

    assert_eq!(statik, dynamic, "static and dynamic path parsers disagreed");
}

/// A static parser must still answer header queries.
#[test]
fn header_access_works_for_a_static_format() {
    let mut parser = SliceReader::<Csv>::new(DATA, options()).expect("parser");
    let headers = parser.headers().expect("headers").expect("present");
    assert_eq!(headers.len(), 2);
    assert_eq!(parser.header_index("size").expect("index"), Some(1));
}
