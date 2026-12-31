// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deserializing two of six columns into a Serde struct, next to the `csv` crate.
//!
//! Every other owned benchmark walks all six fields of a record. This one asks
//! a narrower question: given a header row, deserialize just two non-adjacent
//! columns — `name` and `population` — through Serde into a named struct, and
//! see what the field mapping plus scalar parsing costs on top of the parse.
//! Picking columns 0 and 2 rather than a leading pair is deliberate, so the
//! table reflects selecting fields out of a wider record rather than reading a
//! prefix and stopping.
//!
//! # The two groups
//!
//! `borrowed` deserializes into a struct whose `name` is a `&str` pointing into
//! the record, so nothing is allocated per record and the table isolates the
//! parse plus Serde's field dispatch and integer parsing. `owned` deserializes
//! the same two columns into a struct whose `name` is a `String`, which
//! allocates once per record on both sides. That allocation is the point of the
//! second group: allocator behavior varies with host and load far more than
//! parsing does, so reading `owned` against `borrowed` shows what owning the
//! string adds
//! rather than folding it invisibly into every number. Both groups accumulate
//! the same checksum, which is asserted, so a case cannot drift into
//! deserializing a different column and still look comparable.
//!
//! # Fairness
//!
//! All eight cases read the same `static` corpus with the same dialect, an
//! 8 KiB buffer where one exists, headers enabled on both sides, and pre-sized
//! record buffers so no case grows one while measured. Parsers and records are
//! built in `setup` and dropped in `teardown`, so neither allocation nor
//! deallocation of the machinery is counted.
//!
//! One asymmetry is real and worth naming rather than leaving to be discovered.
//! coseva's [`Line::deserialized`](coseva::Line::deserialized) deserializes
//! straight from parser storage without first materializing an owned record,
//! while `csv` has no borrowed record form: it must read into a `ByteRecord`
//! and deserialize from that. Each side is therefore taking its own natural
//! path rather than being handicapped by the benchmark, but a reader comparing
//! this table to `byte_record`'s — where `csv` also fills a `ByteRecord` —
//! deserves to know that neither group here makes coseva build an owned record.
//!
//! # The corpus
//!
//! Unlike the other three record benchmarks, this corpus carries a header row
//! and is all ASCII. The header exists because a named struct maps its fields
//! to columns by name, so both crates need one to resolve `name` and
//! `population` to columns 0 and 2. It is otherwise the shared fixture row
//! repeated, so the field bytes are identical to the tables beside it.
//!
//! One thing the table cannot be read for is the `rows_1` column. `csv` has to
//! be handed its headers, and taking them in `setup` parses the header row and
//! warms the reader before measuring starts; coseva resolves headers lazily on
//! the first `deserialized` call, which lands inside the measured region. So
//! coseva's `rows_1` carries a fixed startup cost of roughly 9,000 instructions
//! that `csv`'s does not. Differencing the last two columns cancels it, which
//! is why the per-record column is the one to compare.
//!
//! # Interpreting measurements
//!
//! Marginal per-record cost is `(rows_1000 - rows_100) / 900`, which cancels
//! the fixed startup described above. Current runs retain `rows_1` to expose
//! first-record header startup alongside `rows_100` and `rows_1000`.
//!
//! Numeric field identifiers cannot replace string keys for arbitrary Serde
//! visitors: aliases, skipped fields, and custom visitors need string
//! dispatch, and a consumed seed cannot be retried with another key
//! representation.
//!
//! Do not compare numbers from this binary directly against `decode` to
//! measure what `#[derive(CsvDecode)]` saves over Serde. Instruction counts do
//! not carry between benchmark binaries (`fixture.rs` records why); `decode`
//! runs both paths in one binary and answers that question directly.
//!
//! # Where the margin comes from
//!
//! The spread tracks the borrowed `read_record` table rather than the owned
//! ones, and for the same reason: no case here materializes an owned record.
//! Serde reads through a lending record, so a borrowed field points into parser
//! storage and an owned one allocates straight from it, and neither pays for an
//! intermediate copy. `csv` has no lending record to offer, so its `ByteRecord`
//! fill is unavoidable and its `csv_core` kernel is the same byte-at-a-time DFA
//! that sets the floor in every other table.
//!
//! The three coseva cases separate the way they always do. `slice` sees the
//! whole input and parses each record once on demand. `push` and `io` must
//! parse a record to know it fits in the window before anything asks for it, so
//! they carry that scan plus window bookkeeping; the deserialize itself then
//! reuses the record the scan already produced rather than parsing it again.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::hint::black_box;
use std::io::Cursor;

use coseva::ByteRecord;
use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use macro_rules_attribute::apply;
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};

#[macro_use]
mod support;

const BORROWED: &str = "borrowed";
const OWNED: &str = "owned";
const MAPS: &str = "maps";
const BYTE_RECORD: &str = "byte_record";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this file builds its own header-bearing corpus and checksum")]
mod fixture;

use fixture::{BUFFER, FIELDS, ROW, ROW_LEN, drop_it};

/// The header row that names the six columns, so both crates can map struct
/// fields to columns by name.
const HEADER: &[u8] = b"name,state,population,latitude,longitude,active\n";

/// The width of [`HEADER`], the fixed prefix every corpus carries.
const HEADER_LEN: usize = HEADER.len();

/// The `name` and `population` of one [`fixture::ROW`], the two columns this
/// benchmark deserializes, summed the way [`check`] expects.
const PER_RECORD: u64 = 4_500_006;

/// The struct that borrows its string from the record, so no case in the
/// `borrowed` group allocates per record.
#[derive(serde::Deserialize)]
struct CityRef<'input> {
    name: &'input str,
    population: u64,
}

/// The struct that owns its string, so every case in the `owned` group
/// allocates a `String` per record on both sides.
#[derive(serde::Deserialize)]
struct CityOwned {
    name: String,
    population: u64,
}

/// Build an N-byte corpus with a header and repeated data rows.
///
/// Constructed at compile time from [`HEADER`] and [`fixture::ROW`] so no case
/// pays to allocate its input.
const fn corpus<const N: usize>() -> [u8; N] {
    let mut out = [0_u8; N];
    let mut index = 0;
    while index < HEADER_LEN {
        out[index] = HEADER[index];
        index += 1;
    }
    let mut offset = 0;
    while HEADER_LEN + offset < N {
        out[HEADER_LEN + offset] = ROW[offset % ROW_LEN];
        offset += 1;
    }
    out
}

static BUF_1: [u8; HEADER_LEN + ROW_LEN] = corpus();
static BUF_100: [u8; HEADER_LEN + ROW_LEN * 100] = corpus();
static BUF_1000: [u8; HEADER_LEN + ROW_LEN * 1000] = corpus();

static ROWS_1: &[u8] = &BUF_1;
static ROWS_100: &[u8] = &BUF_100;
static ROWS_1000: &[u8] = &BUF_1000;

/// The number of data rows in `input`, excluding its header.
fn rows_in(input: &[u8]) -> u64 {
    ((input.len() - HEADER_LEN) / ROW_LEN) as u64
}

/// Assert the case deserialized the intended two columns of every record.
///
/// Asserted rather than assumed, so a case cannot quietly drift into
/// deserializing a different column and still look comparable. Both the
/// `borrowed` and `owned` groups produce this same checksum.
fn check(total: u64, rows: u64) -> u64 {
    let expected = rows * PER_RECORD;
    assert_eq!(total, expected, "benchmark deserialized the wrong fields");
    total
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(BUFFER)
}

type SliceState = (SliceReader<'static, Csv>, &'static [u8]);
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, &'static [u8]);
type PushState = (ByteReader<Csv>, &'static [u8]);
type CsvState = (
    ::csv::Reader<Cursor<&'static [u8]>>,
    ::csv::ByteRecord,
    ::csv::ByteRecord,
    &'static [u8],
);

fn slice_state(input: &'static [u8]) -> SliceState {
    let parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

fn io_state(input: &'static [u8]) -> IoState {
    let parser = IoReader::<_, Csv>::new(Cursor::new(input), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

fn push_state(input: &'static [u8]) -> PushState {
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

// The generated benchmark module below takes the `csv` name, so the crate
// itself is reached through an absolute path everywhere in this file.
//
// The headers are cloned in setup because reading them inside the measured loop
// would both borrow-conflict with `&mut reader` and measure the wrong thing.
fn csv_state(input: &'static [u8]) -> CsvState {
    let mut reader = ::csv::ReaderBuilder::new()
        .has_headers(true)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(input));
    let headers = reader
        .byte_headers()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .clone();
    (reader, ::csv::ByteRecord::with_capacity(ROW_LEN, FIELDS), headers, input)
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE_BORROWED, BORROWED, "slice_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = slice_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice_borrowed(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let city: CityRef = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    (black_box(check(total, rows_in(input))), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_BORROWED, BORROWED, "io_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = io_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = io_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = io_state, teardown = drop_it)]
fn io_borrowed(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let city: CityRef = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    (black_box(check(total, rows_in(input))), parser)
}

// `finish` stays inside the measured region because it signals EOF once per
// stream, even for these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH_BORROWED, BORROWED, "push_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = push_state, teardown = drop_it)]
fn push_borrowed(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    {
        let mut items = parser.push(input).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain_borrowed(&mut items));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain_borrowed(&mut tail));
    (black_box(check(total, rows_in(input))), tail)
}

fn drain_borrowed<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let city: CityRef = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    total
}

// The `csv` crate deserializing from its own `ByteRecord`, since it has no
// borrowed record form to deserialize straight from parser storage.
#[apply(benchmark!)]
#[metabench::benchmark(CSV_BORROWED, BORROWED, "csv_borrowed")]
#[bench::rows_1(args = (ROWS_1), setup = csv_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = csv_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = csv_state, teardown = drop_it)]
fn csv_borrowed(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, ::csv::ByteRecord) {
    let (mut reader, mut record, headers, input) = state;
    let mut total = 0_u64;
    while reader
        .read_byte_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let city: CityRef = record
            .deserialize(Some(&headers))
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    (black_box(check(total, rows_in(input))), reader, record, headers)
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE_OWNED, OWNED, "slice_owned")]
#[bench::rows_1(args = (ROWS_1), setup = slice_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice_owned(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let city: CityOwned = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    (black_box(check(total, rows_in(input))), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_OWNED, OWNED, "io_owned")]
#[bench::rows_1(args = (ROWS_1), setup = io_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = io_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = io_state, teardown = drop_it)]
fn io_owned(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let city: CityOwned = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    (black_box(check(total, rows_in(input))), parser)
}

// `finish` stays inside the measured region because it signals EOF once per
// stream, even for these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH_OWNED, OWNED, "push_owned")]
#[bench::rows_1(args = (ROWS_1), setup = push_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = push_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = push_state, teardown = drop_it)]
fn push_owned(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    {
        let mut items = parser.push(input).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain_owned(&mut items));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain_owned(&mut tail));
    (black_box(check(total, rows_in(input))), tail)
}

fn drain_owned<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let city: CityOwned = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    total
}

// The `csv` crate deserializing an owned struct from its own `ByteRecord`.
#[apply(benchmark!)]
#[metabench::benchmark(CSV_OWNED, OWNED, "csv_owned")]
#[bench::rows_1(args = (ROWS_1), setup = csv_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = csv_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = csv_state, teardown = drop_it)]
fn csv_owned(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, ::csv::ByteRecord) {
    let (mut reader, mut record, headers, input) = state;
    let mut total = 0_u64;
    while reader
        .read_byte_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let city: CityOwned = record
            .deserialize(Some(&headers))
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(city.name.len() as u64 + city.population);
    }
    (black_box(check(total, rows_in(input))), reader, record, headers)
}

/// Map key that borrows from `'de` when the deserializer calls
/// `visit_borrowed_str` and falls back to an owned allocation on `visit_str`.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct FlexKey<'de>(Cow<'de, str>);

impl<'de> serde::Deserialize<'de> for FlexKey<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FlexKeyVisitor;
        impl<'de> Visitor<'de> for FlexKeyVisitor {
            type Value = FlexKey<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string key")
            }

            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(FlexKey(Cow::Borrowed(v)))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(FlexKey(Cow::Owned(v.to_owned())))
            }
        }
        deserializer.deserialize_str(FlexKeyVisitor)
    }
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE_MAP_FLEX_KEYS, MAPS, "slice_map_flex_keys")]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice_map_flex_keys(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let map: BTreeMap<FlexKey<'_>, &str> = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        assert_eq!(map.len(), FIELDS, "benchmark deserialized the wrong map width");
        total = total.wrapping_add(map.len() as u64);
    }
    assert_eq!(total, rows_in(input) * FIELDS as u64);
    (black_box(total), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE_MAP_OWNED_KEYS, MAPS, "slice_map_owned_keys")]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice_map_owned_keys(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let map: BTreeMap<String, &str> = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        assert_eq!(map.len(), FIELDS, "benchmark deserialized the wrong map width");
        total = total.wrapping_add(map.len() as u64);
    }
    assert_eq!(total, rows_in(input) * FIELDS as u64);
    (black_box(total), parser)
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE_MAP_BORROWED_KEYS, MAPS, "slice_map_borrowed_keys")]
#[bench::rows_100(args = (ROWS_100), setup = slice_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_state, teardown = drop_it)]
fn slice_map_borrowed_keys(state: SliceState) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let map: BTreeMap<&str, &str> = line
            .deserialized()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        assert_eq!(map.len(), FIELDS, "benchmark deserialized the wrong map width");
        total = total.wrapping_add(map.len() as u64);
    }
    assert_eq!(total, rows_in(input) * FIELDS as u64);
    (black_box(total), parser)
}

/// Zero-allocation map target used to isolate header duplicate detection in
/// `StructCache::first_repeated_column`.
struct IgnoredMap(usize);

impl<'de> serde::Deserialize<'de> for IgnoredMap {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CountEntries;
        impl<'de> Visitor<'de> for CountEntries {
            type Value = IgnoredMap;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a CSV record map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut count = 0;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                    count += 1;
                }
                Ok(IgnoredMap(count))
            }
        }
        deserializer.deserialize_map(CountEntries)
    }
}

fn headed_csv(columns: usize) -> (Vec<u8>, usize) {
    let mut buf = Vec::with_capacity(columns * 10);
    for col in 0..columns {
        if col > 0 {
            buf.push(b',');
        }
        buf.extend_from_slice(format!("c{col:03}").as_bytes());
    }
    buf.push(b'\n');
    for col in 0..columns {
        if col > 0 {
            buf.push(b',');
        }
        buf.push(b'1');
    }
    buf.push(b'\n');
    (buf, columns)
}

#[apply(benchmark!)]
#[metabench::benchmark(MAP_HEADER_DEDUP, MAPS, "map_header_dedup")]
#[bench::cols_6(args = (6), setup = headed_csv, teardown = drop_it)]
#[bench::cols_32(args = (32), setup = headed_csv, teardown = drop_it)]
#[bench::cols_80(args = (80), setup = headed_csv, teardown = drop_it)]
fn map_header_dedup(state: (Vec<u8>, usize)) -> (usize, Vec<u8>) {
    let (input, columns) = state;
    let mut parser = SliceReader::<Csv>::new(&input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .expect("benchmark corpus has one data row");
    let IgnoredMap(count) = line
        .deserialized()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(count, columns, "benchmark deserialized the wrong column count");
    (black_box(count), input)
}

/// Minimal sequence-of-byte-sequences deserializer modeling JSON-style
/// `ByteRecord` deserialization without JSON parsing overhead.
struct ByteSeqRecord<'a> {
    fields: &'a [&'a [u8]],
    hinted: bool,
}

struct ByteSeqField<'a> {
    bytes: &'a [u8],
    hinted: bool,
}

impl<'de> serde::Deserializer<'de> for ByteSeqRecord<'de> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

impl<'de> SeqAccess<'de> for ByteSeqRecord<'de> {
    type Error = de::value::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        let Some((&first, rest)) = self.fields.split_first() else {
            return Ok(None);
        };
        self.fields = rest;
        seed.deserialize(ByteSeqField {
            bytes: first,
            hinted: self.hinted,
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.fields.len())
    }
}

impl<'de> serde::Deserializer<'de> for ByteSeqField<'de> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(self)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        byte_buf unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

impl<'de> SeqAccess<'de> for ByteSeqField<'de> {
    type Error = de::value::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        let Some((&byte, rest)) = self.bytes.split_first() else {
            return Ok(None);
        };
        self.bytes = rest;
        seed.deserialize(de::value::U8Deserializer::new(byte)).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        self.hinted.then_some(self.bytes.len())
    }
}

static SEQ_FIELDS_16: [&[u8]; 16] = [b"0123456789abcdef"; 16];

#[apply(benchmark!)]
#[metabench::benchmark(BYTE_RECORD_SEQ, BYTE_RECORD, "byte_record_seq")]
#[bench::fields_16_unhinted(args = (false), teardown = drop_it)]
#[bench::fields_16_hinted(args = (true), teardown = drop_it)]
fn byte_record_seq(hinted: bool) -> ByteRecord {
    let record = <ByteRecord as serde::Deserialize>::deserialize(ByteSeqRecord {
        fields: &SEQ_FIELDS_16,
        hinted,
    })
    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(record.len(), SEQ_FIELDS_16.len());
    assert_eq!(record.as_slice().len(), SEQ_FIELDS_16.len() * 16);
    black_box(record)
}

suite!(
    SLICE_BORROWED,
    IO_BORROWED,
    PUSH_BORROWED,
    CSV_BORROWED,
    SLICE_OWNED,
    IO_OWNED,
    PUSH_OWNED,
    CSV_OWNED,
    SLICE_MAP_FLEX_KEYS,
    SLICE_MAP_OWNED_KEYS,
    SLICE_MAP_BORROWED_KEYS,
    MAP_HEADER_DEDUP,
    BYTE_RECORD_SEQ,
);
