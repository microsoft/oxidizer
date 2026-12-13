// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The `metrics` and `quoted` matrix documents read with tab and semicolon
//! delimiters, beside the comma originals.
//!
//! Each variant is the comma document with every delimiting comma replaced and
//! nothing else changed: the quoting, the line breaks, and the field contents
//! are the same bytes. A tab or semicolon case divided by the comma case of the
//! same document is then what the dialect itself costs.
//!
//! These cases live in their own binary rather than in `matrix.rs` because
//! adding cases to a bench file can move the code generation of the cases
//! already in it.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::sync::LazyLock;

use coseva::ByteRecord;
use coseva::config::{Headers, ParseOptions};
use coseva::format::{Csv, CsvFormat, Semicolon, StaticFormat, Tsv};
use coseva::stream::adapters::SliceReader;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const DELIMITERS: &str = "delimiters";

#[path = "documents.rs"]
mod documents;

use documents::{Document, check, document};

/// Replace every delimiting comma with `delimiter` for the controlled corpus.
///
/// This fixture-specific shortcut relies on the `metrics` and `quoted`
/// documents built by `documents::Builder::quoted`, where embedded quotes are
/// always written as doubled `""` pairs. Toggling `quoted` on every `"` byte
/// therefore preserves odd/even quote parity before every field delimiter
/// without implementing a general quote-or-escape grammar.
fn redelimit(source: &Document, delimiter: u8) -> Vec<u8> {
    assert_ne!(delimiter, b',', "comma fixtures borrow the original document bytes");
    assert!(
        !source.bytes.contains(&delimiter),
        "`{}` already holds the replacement delimiter",
        source.name
    );
    let mut quoted = false;
    source
        .bytes
        .iter()
        .map(|&byte| match byte {
            b'"' => {
                quoted = !quoted;
                byte
            }
            b',' if !quoted => delimiter,
            _ => byte,
        })
        .collect()
}

struct Variant {
    name: &'static str,
    delimiter: u8,
    bytes: Vec<u8>,
}

static VARIANTS: LazyLock<Vec<Variant>> = LazyLock::new(|| {
    let mut variants = Vec::new();
    for name in ["metrics", "quoted"] {
        for delimiter in *b"\t;" {
            variants.push(Variant {
                name,
                delimiter,
                bytes: redelimit(document(name), delimiter),
            });
        }
    }
    variants
});

fn variant(name: &str, delimiter: u8) -> &'static [u8] {
    if delimiter == b',' {
        return document(name).bytes.as_slice();
    }
    &VARIANTS
        .iter()
        .find(|variant| variant.name == name && variant.delimiter == delimiter)
        .unwrap_or_else(|| panic!("no `{name}` variant for {delimiter:#04x}"))
        .bytes
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord)
}

fn drop_it<T>(value: T) {
    drop(value);
}

type State<F> = (SliceReader<'static, F>, &'static Document);

fn state<F: StaticFormat>(name: &'static str, delimiter: u8) -> State<F> {
    let parser =
        SliceReader::<F>::new(variant(name, delimiter), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, document(name))
}

fn comma_state(name: &'static str) -> State<Csv> {
    state(name, b',')
}

fn tab_state(name: &'static str) -> State<Tsv> {
    state(name, b'\t')
}

fn semicolon_state(name: &'static str) -> State<Semicolon> {
    state(name, b';')
}

macro_rules! bail {
    ($result:expr) => {
        $result.unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    };
}

fn read_records<F: CsvFormat>(parser: &mut SliceReader<'static, F>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        let record = bail!(line.record());
        for field in &record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    total
}

fn read_byte_records<F: CsvFormat>(parser: &mut SliceReader<'static, F>, record: &mut ByteRecord) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = bail!(parser.next_line()) {
        bail!(line.read_byte_record_into(record));
        for field in &*record {
            total = total.wrapping_add(field.len() as u64);
        }
    }
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(RECORD_COMMA, DELIMITERS, "record_comma")]
#[bench::metrics(args = ("metrics"), setup = comma_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = comma_state, teardown = drop_it)]
fn record_comma(state: State<Csv>) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, document) = state;
    let total = read_records(&mut parser);
    (black_box(check(total, document)), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(RECORD_TAB, DELIMITERS, "record_tab")]
#[bench::metrics(args = ("metrics"), setup = tab_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = tab_state, teardown = drop_it)]
fn record_tab(state: State<Tsv>) -> (u64, SliceReader<'static, Tsv>) {
    let (mut parser, document) = state;
    let total = read_records(&mut parser);
    (black_box(check(total, document)), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(RECORD_SEMICOLON, DELIMITERS, "record_semicolon")]
#[bench::metrics(args = ("metrics"), setup = semicolon_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = semicolon_state, teardown = drop_it)]
fn record_semicolon(state: State<Semicolon>) -> (u64, SliceReader<'static, Semicolon>) {
    let (mut parser, document) = state;
    let total = read_records(&mut parser);
    (black_box(check(total, document)), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_RECORD_COMMA, DELIMITERS, "byte_record_comma")]
#[bench::metrics(args = ("metrics"), setup = comma_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = comma_state, teardown = drop_it)]
fn byte_record_comma(state: State<Csv>) -> (u64, SliceReader<'static, Csv>, ByteRecord) {
    let (mut parser, document) = state;
    let mut record = ByteRecord::new();
    let total = read_byte_records(&mut parser, &mut record);
    (black_box(check(total, document)), parser, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_RECORD_TAB, DELIMITERS, "byte_record_tab")]
#[bench::metrics(args = ("metrics"), setup = tab_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = tab_state, teardown = drop_it)]
fn byte_record_tab(state: State<Tsv>) -> (u64, SliceReader<'static, Tsv>, ByteRecord) {
    let (mut parser, document) = state;
    let mut record = ByteRecord::new();
    let total = read_byte_records(&mut parser, &mut record);
    (black_box(check(total, document)), parser, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_RECORD_SEMICOLON, DELIMITERS, "byte_record_semicolon")]
#[bench::metrics(args = ("metrics"), setup = semicolon_state, teardown = drop_it)]
#[bench::quoted(args = ("quoted"), setup = semicolon_state, teardown = drop_it)]
fn byte_record_semicolon(state: State<Semicolon>) -> (u64, SliceReader<'static, Semicolon>, ByteRecord) {
    let (mut parser, document) = state;
    let mut record = ByteRecord::new();
    let total = read_byte_records(&mut parser, &mut record);
    (black_box(check(total, document)), parser, record)
}

suite!(
    RECORD_COMMA,
    RECORD_TAB,
    RECORD_SEMICOLON,
    BYTE_RECORD_COMMA,
    BYTE_RECORD_TAB,
    BYTE_RECORD_SEMICOLON
);
