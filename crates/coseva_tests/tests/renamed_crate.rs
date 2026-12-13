// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The `coseva` package is depended on under the name `renamed_coseva` (see
//! this test package's `Cargo.toml`). Binding it back to the crate-root name `coseva`
//! is all a downstream consumer needs for the derive's absolute `::coseva::…`
//! paths and the exported `csv_format!` macro to resolve.

extern crate renamed_coseva as coseva;

use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::csv_format;
use coseva::encoding::{CsvDecode, CsvEncode};
use coseva::format::StaticFormat;
use coseva::stream::adapters::SliceReader;

#[derive(CsvDecode, CsvEncode)]
struct City {
    name: String,
    population: u64,
}

csv_format! {
    /// Pipe-delimited format resolved through a renamed dependency.
    pub struct Pipes = FormatOptions::CSV.delimiter(b'|');
}

#[test]
fn derives_and_format_macro_resolve_a_renamed_dependency() {
    assert_eq!(<City as CsvDecode>::field_names(), &["name", "population"]);
    assert_eq!(<City as CsvEncode>::field_names(), &["name", "population"]);
    assert_eq!(Pipes::FORMAT, FormatOptions::CSV.delimiter(b'|'));

    let mut parser = SliceReader::<Pipes>::new(b"left|right\n", ParseOptions::new().headers(Headers::None)).expect("parser");
    let mut line = parser.next_line().expect("read").expect("record");
    let record = line.record().expect("record");
    assert_eq!(record.get(0), Some(&b"left"[..]));
    assert_eq!(record.get(1), Some(&b"right"[..]));
}
