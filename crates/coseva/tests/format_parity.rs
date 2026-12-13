// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A statically formatted parser must expose the same API as a dynamic one.
//!
//! The format type parameter defaults to `Dynamic`, so an inherent `impl`
//! written against `IoReader<R>` or `SliceReader<'a>` silently attaches only
//! to the dynamic instantiation. That is invisible until somebody names a
//! format and finds the method missing, so these tests call the whole surface
//! through a static format. They are compile-time assertions first: if a
//! method regresses to dynamic-only, this file stops building.

#![expect(clippy::expect_used, reason = "a test asserts by panicking")]

use std::io::Cursor;

use coseva::config::{FormatOptions, ParseOptions};
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::{ByteRecord, Error};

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

/// Every owned-record iterator must exist on a static `SliceReader`.
#[test]
fn slice_parser_iterators_work_for_a_static_format() {
    let mut parser = SliceReader::<Csv>::new(DATA, options()).expect("parser");
    checked_rows(parser.byte_records());

    let mut parser = SliceReader::<Csv>::new(DATA, options()).expect("parser");
    checked_rows(parser.text_records().map(|row| row.map(ByteRecord::from)));

    let mut parser = SliceReader::<Csv>::new(DATA, options()).expect("parser");
    let decoded: Vec<Row> = parser.decoded_records::<Row>().collect::<Result<_, _>>().expect("decode");
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[1].name, "beta");
    assert_eq!(decoded[1].size, 2);
}

/// Every owned-record iterator must exist on a static `IoReader`.
#[test]
fn io_parser_iterators_work_for_a_static_format() {
    let mut parser = IoReader::<_, Csv>::new(Cursor::new(DATA.to_vec()), options()).expect("parser");
    checked_rows(parser.byte_records());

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
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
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
