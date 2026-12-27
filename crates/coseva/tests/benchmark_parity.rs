// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Proof that the published benchmark comparisons measure what they claim to.
//!
//! A performance comparison is only worth printing if both sides do the same
//! work. That property does not survive refactoring on its own: a front end
//! configured to skip headers while its counterpart resolves them, a case that
//! stops reading a column, or an unescaping path that quietly returns the raw
//! bytes would all still produce a plausible table, and the number would be
//! smaller for a reason that has nothing to do with speed.
//!
//! Every benchmark already asserts its own checksum through a `check` function,
//! so a divergence is caught the moment a suite runs. But the suites run under
//! Callgrind, which means they do not run in `cargo test`, so in practice
//! nothing checks them between one deliberate measuring session and
//! the next. This file is what closes that window.
//!
//! # What is shared with the benchmarks, and what is restated
//!
//! `benches/fixture.rs` is pulled in by `#[path]`, so the corpus, the field
//! widths and the expected-value formula are the *same code* the suites use. A
//! change to the corpus that invalidated a comparison would fail here without
//! anyone remembering to update this file, which is the property worth having:
//! the corpus is where a silent divergence actually hides, because both sides
//! read it and neither mentions it.
//!
//! The measured bodies themselves are restated rather than shared, because they
//! live behind `#[metabench::benchmark]` in binaries that cannot be imported.
//! What is asserted is therefore not "the benchmark body is correct" but the
//! weaker and still useful "the workload each pair describes agrees across all
//! four sides and matches the fixture's own formula". Where a suite pins a
//! configuration that the comparison depends on — headers off, a shared buffer
//! capacity — this file pins the same one and says so.
//!
//! # What each test pins down
//!
//! - **Record counts.** coseva and `csv` must consume the same header row and
//!   yield the same number of records.
//! - **Checksums.** Every side of a pair must return a bit-identical value, and
//!   that value is additionally checked against `fixture`'s own formula, so a
//!   bug shared by both sides still fails.
//! - **Unescaping.** The `quoted` suite's corpora write fields with different
//!   quoting and escape patterns that all decode to the same per-record byte
//!   length (escaped fields differ in content while retaining their lengths),
//!   so a correct parser returns one byte-length checksum and record count for
//!   each shape. A case that skipped unescaping would return a larger total.
//! - **Shortcut equivalence.** Predicate pushdown must find exactly the records
//!   the same scan finds by hand, which is what `filter`'s `manual` row claims.

#![expect(clippy::expect_used, reason = "an invalid benchmark fixture must fail loudly")]

use std::io::Cursor;

use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, Column, Predicate, TextRecord};

#[path = "../benches/filter_corpus.rs"]
#[expect(dead_code, reason = "the filter corpus serves benchmark targets")]
mod filter_corpus;

#[path = "../benches/fixture.rs"]
#[expect(dead_code, reason = "the fixture serves several benchmark targets")]
mod fixture;

#[path = "../benches/quoted_corpus.rs"]
#[expect(dead_code, reason = "the quoted corpus serves benchmark targets")]
mod quoted_corpus;

use fixture::{BUFFER, FIELD_BYTES, FIELDS, ROW_LEN, ROWS_1, ROWS_10, ROWS_100, ROWS_1000};

/// The parse options every headerless record suite pins.
///
/// `byte_record`, `text_record`, `quoted` and `filter` all build exactly this.
/// The buffer capacity is set explicitly on both sides of every comparison so
/// that a pair cannot quietly become a comparison of default buffer sizes.
fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER)
}

/// The `csv` reader every headerless comparison pins, matching [`options`].
fn csv_reader(input: &[u8]) -> ::csv::Reader<Cursor<&[u8]>> {
    ::csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(input))
}

/// Every corpus size the record suites measure.
fn corpora() -> [&'static [u8]; 4] {
    [ROWS_1, ROWS_10, ROWS_100, ROWS_1000]
}

fn assert_text_record_parity(input: &[u8], headers: Headers, context: &str) {
    let has_headers = headers == Headers::FirstRecord;
    let options = ParseOptions::new().headers(headers).buffer_capacity(BUFFER);
    let mut parser = SliceReader::<Csv>::new(input, options).expect("coseva parser");
    let mut reader = ::csv::ReaderBuilder::new()
        .has_headers(has_headers)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(input));
    let mut text = TextRecord::new();
    let mut csv = ::csv::StringRecord::new();
    let mut record_index = 0_u64;

    loop {
        let line = parser.next_line().expect("coseva record");
        let has_csv = reader.read_record(&mut csv).expect("csv record");
        assert_eq!(line.is_some(), has_csv, "{context}: parsers disagree at record {record_index}");
        let Some(mut line) = line else {
            break;
        };

        line.read_text_record_into(&mut text).expect("valid UTF-8 record");
        assert_eq!(text.len(), csv.len(), "{context}: field count differs at record {record_index}");
        for field_index in 0..text.len() {
            assert_eq!(
                text.get(field_index).map(str::as_bytes),
                csv.get(field_index).map(str::as_bytes),
                "{context}: field {field_index} differs at record {record_index}"
            );
        }
        record_index += 1;
    }
}

/// The total decoded field length and record count a side reported.
#[derive(Debug, PartialEq, Eq)]
struct Walked {
    bytes: u64,
    records: u64,
}

fn sum_byte_record(record: &ByteRecord) -> u64 {
    (0..record.len()).fold(0_u64, |total, index| {
        total.wrapping_add(record.get(index).map_or(0, <[u8]>::len) as u64)
    })
}

fn slice_side(input: &[u8]) -> Walked {
    let mut parser = SliceReader::<Csv>::new(input, options()).expect("parser");
    let mut record = ByteRecord::with_capacity(FIELDS, ROW_LEN);
    let mut walked = Walked { bytes: 0, records: 0 };
    while let Some(mut line) = parser.next_line().expect("parse") {
        line.read_byte_record_into(&mut record).expect("record");
        walked.bytes = walked.bytes.wrapping_add(sum_byte_record(&record));
        walked.records += 1;
    }
    walked
}

fn io_side(input: &[u8]) -> Walked {
    let mut parser = IoReader::<_, Csv>::new(Cursor::new(input), options()).expect("parser");
    let mut record = ByteRecord::with_capacity(FIELDS, ROW_LEN);
    let mut walked = Walked { bytes: 0, records: 0 };
    while let Some(mut line) = parser.next_line().expect("parse") {
        line.read_byte_record_into(&mut record).expect("record");
        walked.bytes = walked.bytes.wrapping_add(sum_byte_record(&record));
        walked.records += 1;
    }
    walked
}

fn drain<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>, record: &mut ByteRecord, walked: &mut Walked) {
    while items.read_byte_record_into(record).expect("record") {
        walked.bytes = walked.bytes.wrapping_add(sum_byte_record(record));
        walked.records += 1;
    }
}

fn push_side(input: &[u8]) -> Walked {
    let mut parser = ByteReader::<Csv>::new(options()).expect("parser");
    let mut record = ByteRecord::with_capacity(FIELDS, ROW_LEN);
    let mut walked = Walked { bytes: 0, records: 0 };
    {
        let mut items = parser.push(input).expect("push");
        drain(&mut items, &mut record, &mut walked);
    }
    let mut items = parser.finish().expect("finish");
    drain(&mut items, &mut record, &mut walked);
    walked
}

fn csv_side(input: &[u8]) -> Walked {
    let mut reader = csv_reader(input);
    let mut record = ::csv::ByteRecord::with_capacity(ROW_LEN, FIELDS);
    let mut walked = Walked { bytes: 0, records: 0 };
    while reader.read_byte_record(&mut record).expect("parse") {
        for field in &record {
            walked.bytes = walked.bytes.wrapping_add(field.len() as u64);
        }
        walked.records += 1;
    }
    walked
}

/// Every side of a record-shape comparison walks the same records.
///
/// This is the property the `byte_record`, `text_record` and `read_record`
/// tables rest on: all four rows read the same bytes and reach the same total,
/// so the only thing separating their numbers is how much work each one does to
/// get there.
#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn record_shape_sides_agree() {
    for input in corpora() {
        assert_text_record_parity(input, Headers::None, "focused TextRecord");
        let records = (input.len() / ROW_LEN) as u64;
        let expected = Walked {
            bytes: records * FIELD_BYTES,
            records,
        };

        // Checked against the fixture's own formula rather than against each
        // other, so a bug present on every side still fails.
        assert_eq!(slice_side(input), expected, "slice, {records} rows");
        assert_eq!(io_side(input), expected, "io, {records} rows");
        assert_eq!(push_side(input), expected, "push, {records} rows");
        assert_eq!(csv_side(input), expected, "csv, {records} rows");
    }
}

/// Quoting changes the bytes on the wire while preserving decoded field lengths
/// and record counts across all six `benches/quoted.rs` workloads.
///
/// Escaped fields differ in content while retaining their lengths: `"Bo""ton"`
/// unescapes to `Bo"ton` (6 bytes, matching `Boston`), and `"Ma""sachusetts"`
/// unescapes to `Ma"sachusetts` (13 bytes, matching `Massachusetts`). A
/// regression that returned raw bytes or stopped collapsing doubled quotes
/// would inflate the byte total and fail here.
#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn quoted_corpora_match_decoded_byte_totals_and_counts() {
    type CorpusCase<'a> = (&'a str, [(&'a [u8], u64); 4]);

    let four_front_end_cases: [CorpusCase<'_>; 4] = [
        (
            "plain",
            [
                (&quoted_corpus::PLAIN_1, 1),
                (&quoted_corpus::PLAIN_10, 10),
                (&quoted_corpus::PLAIN_100, 100),
                (&quoted_corpus::PLAIN_1000, 1000),
            ],
        ),
        (
            "quoted",
            [
                (&quoted_corpus::QUOTED_1, 1),
                (&quoted_corpus::QUOTED_10, 10),
                (&quoted_corpus::QUOTED_100, 100),
                (&quoted_corpus::QUOTED_1000, 1000),
            ],
        ),
        (
            "interior",
            [
                (&quoted_corpus::INTERIOR_1, 1),
                (&quoted_corpus::INTERIOR_10, 10),
                (&quoted_corpus::INTERIOR_100, 100),
                (&quoted_corpus::INTERIOR_1000, 1000),
            ],
        ),
        (
            "escaped",
            [
                (&quoted_corpus::ESCAPED_1, 1),
                (&quoted_corpus::ESCAPED_10, 10),
                (&quoted_corpus::ESCAPED_100, 100),
                (&quoted_corpus::ESCAPED_1000, 1000),
            ],
        ),
    ];

    for (name, sizes) in four_front_end_cases {
        for (input, rows) in sizes {
            let expected = Walked {
                bytes: rows * FIELD_BYTES,
                records: rows,
            };
            assert_eq!(slice_side(input), expected, "{name} slice, {rows} rows");
            assert_eq!(io_side(input), expected, "{name} io, {rows} rows");
            assert_eq!(push_side(input), expected, "{name} push, {rows} rows");
            assert_eq!(csv_side(input), expected, "{name} csv, {rows} rows");
        }
    }

    let slice_only_cases: [CorpusCase<'_>; 2] = [
        (
            "dense",
            [
                (&quoted_corpus::DENSE_1, 1),
                (&quoted_corpus::DENSE_10, 10),
                (&quoted_corpus::DENSE_100, 100),
                (&quoted_corpus::DENSE_1000, 1000),
            ],
        ),
        (
            "mixed",
            [
                (&quoted_corpus::MIXED_4, 4),
                (&quoted_corpus::MIXED_40, 40),
                (&quoted_corpus::MIXED_100, 100),
                (&quoted_corpus::MIXED_1000, 1000),
            ],
        ),
    ];

    for (name, sizes) in slice_only_cases {
        for (input, rows) in sizes {
            let expected = Walked {
                bytes: rows * FIELD_BYTES,
                records: rows,
            };
            assert_eq!(slice_side(input), expected, "{name} slice, {rows} rows");
        }
    }
}

/// Count matches through predicate pushdown.
fn filtered(input: &[u8], predicate: &Predicate) -> u64 {
    let mut parser = SliceReader::<Csv>::new(input, options()).expect("parser");
    let mut found = 0;
    while parser.next_matching_line(predicate).expect("parse").is_some() {
        found += 1;
    }
    found
}

/// Count the same matches by reading every record and testing `column`.
fn filtered_manually(input: &[u8], column: usize, test: impl Fn(&[u8]) -> bool) -> u64 {
    let mut parser = SliceReader::<Csv>::new(input, options()).expect("parser");
    let mut record = ByteRecord::with_capacity(FIELDS, ROW_LEN);
    let mut found = 0;
    while let Some(mut line) = parser.next_line().expect("parse") {
        line.read_byte_record_into(&mut record).expect("record");
        if record.get(column).is_some_and(&test) {
            found += 1;
        }
    }
    found
}

/// Pushdown finds exactly the records the same scan finds by hand.
///
/// `benches/filter.rs` publishes `filtered` against `manual` and says plainly
/// that `manual` is the row that matters, because it is the same crate over the
/// same bytes with only the filter changing. That comparison means nothing
/// unless both rows find the same records across both early and late columns at
/// every selectivity the suite measures.
#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn pushdown_matches_a_manual_scan() {
    let cases: [(&[u8], usize, u64); 3] = [
        (&filter_corpus::ALL, 1, 1000),
        (&filter_corpus::HUNDREDTH, 100, 10),
        (&filter_corpus::THOUSANDTH, 1000, 1),
    ];

    for (input, stride, expected) in cases {
        for (label, column, hit, needle) in [
            ("early", 0, filter_corpus::EARLY_HIT, filter_corpus::EARLY_NEEDLE),
            ("late", 5, filter_corpus::LATE_HIT, filter_corpus::LATE_NEEDLE),
        ] {
            let equals = filtered(input, &Predicate::equals(column, hit));
            let equals_manual = filtered_manually(input, column, |field| field == hit);
            assert_eq!(equals, expected, "{label} equals pushdown, stride {stride}");
            assert_eq!(equals_manual, expected, "{label} equals manual, stride {stride}");

            let contains = filtered(input, &Predicate::contains(column, needle));
            let contains_manual = filtered_manually(input, column, |field| field.windows(needle.len()).any(|w| w == needle));
            assert_eq!(contains, expected, "{label} contains pushdown, stride {stride}");
            assert_eq!(contains_manual, expected, "{label} contains manual, stride {stride}");
        }
    }
}

/// A `Column::Name` predicate resolves to the same column an index does.
///
/// The filter suite measures index predicates, but the crate publishes both
/// forms as the same feature, so the named form is checked to find the same
/// records rather than left to a benchmark nobody runs.
#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn named_and_indexed_predicates_agree() {
    let mut input = Vec::from(&b"city,state,population,latitude,longitude,active\n"[..]);
    input.extend_from_slice(&filter_corpus::HUNDREDTH);

    let headed = || ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(BUFFER);

    let count = |predicate: Predicate| {
        let mut parser = SliceReader::<Csv>::new(&input, headed()).expect("parser");
        let mut found = 0;
        while parser.next_matching_line(&predicate).expect("parse").is_some() {
            found += 1;
        }
        found
    };

    let by_index = count(Predicate::equals(0, filter_corpus::EARLY_HIT));
    let by_name = count(Predicate::equals(Column::from("city"), filter_corpus::EARLY_HIT));
    assert_eq!(by_index, 10, "the corpus matches every hundredth record");
    assert_eq!(by_name, by_index, "named and indexed must agree");
}

// `benches/matrix.rs` is the source of `docs/PERF.md`, and it publishes three
// coseva-versus-`csv` pairs over five documents. Its own module documentation
// promises that these assertions run without valgrind; this is where that
// promise is kept. As above, the corpus is shared by `#[path]` and the measured
// bodies are restated, so what is pinned is that every side of every published
// pair agrees with a checksum the generator computed and none of them did.

#[path = "../benches/documents.rs"]
mod documents;

use documents::{DOCUMENTS, Document};

/// The configuration every matrix case pins, on both sides.
///
/// The matrix resolves headers where the suites above do not, because a
/// customer reading a real file has a header row. Both crates are given the
/// same buffer for the same reason the headerless comparisons are.
fn matrix_options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(BUFFER)
}

fn matrix_csv_reader(input: &[u8]) -> ::csv::Reader<Cursor<&[u8]>> {
    ::csv::ReaderBuilder::new()
        .has_headers(true)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(input))
}

/// Walk a document with every front end, and assert all three agree.
///
/// Takes the per-line body rather than repeating the three drive loops five
/// times over. The returned checksum is whatever the body accumulated, which
/// each caller then holds against the generator's own figure.
fn walk_every_front_end(document: &Document, mut body: impl FnMut(&mut coseva::Line<'_, Csv>) -> u64) -> u64 {
    let input = &*document.bytes;
    let expected_records = document.records as u64;

    let mut parser = SliceReader::<Csv>::new(input, matrix_options()).expect("parser");
    let mut slice_total = 0_u64;
    let mut slice_records = 0_u64;
    while let Some(mut line) = parser.next_line().expect("parse") {
        slice_total = slice_total.wrapping_add(body(&mut line));
        slice_records += 1;
    }

    let mut parser = IoReader::<_, Csv>::new(Cursor::new(input), matrix_options()).expect("parser");
    let mut io_total = 0_u64;
    let mut io_records = 0_u64;
    while let Some(mut line) = parser.next_line().expect("parse") {
        io_total = io_total.wrapping_add(body(&mut line));
        io_records += 1;
    }

    // Fed a byte at a time, which the measured version does not do. A push
    // parser that mishandled a record split across a chunk boundary would still
    // measure well at 256 KiB a go; the interesting boundaries are only reached
    // by making every byte a boundary, and this is a test rather than a
    // measurement so it can afford to.
    let mut parser = ByteReader::<Csv>::new(matrix_options()).expect("parser");
    let mut push_total = 0_u64;
    let mut push_records = 0_u64;
    for byte in input.chunks(1) {
        let mut items = parser.push(byte).expect("push");
        while let Some(mut line) = items.next_line().expect("parse") {
            push_total = push_total.wrapping_add(body(&mut line));
            push_records += 1;
        }
    }
    let mut items = parser.finish().expect("finish");
    while let Some(mut line) = items.next_line().expect("parse") {
        push_total = push_total.wrapping_add(body(&mut line));
        push_records += 1;
    }

    let name = document.name;
    assert_eq!(slice_records, expected_records, "`{name}`: slice yielded wrong record count");
    assert_eq!(io_records, expected_records, "`{name}`: io yielded wrong record count");
    assert_eq!(push_records, expected_records, "`{name}`: push yielded wrong record count");
    assert_eq!(slice_total, io_total, "`{name}`: slice and io must agree");
    assert_eq!(slice_total, push_total, "`{name}`: slice and push must agree");
    slice_total
}

#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn matrix_record_shapes_agree_with_the_generator() {
    for document in &*DOCUMENTS {
        let name = document.name;

        let borrowed = walk_every_front_end(document, |line| {
            let record = line.record().expect("record");
            record.into_iter().fold(0_u64, |total, field| total + field.len() as u64)
        });

        let mut text = TextRecord::new();
        let owned_text = walk_every_front_end(document, |line| {
            line.read_text_record_into(&mut text).expect("record");
            (0..text.len()).fold(0_u64, |total, index| total + text.get(index).map_or(0, str::len) as u64)
        });

        let mut bytes = ByteRecord::new();
        let owned_bytes = walk_every_front_end(document, |line| {
            line.read_byte_record_into(&mut bytes).expect("record");
            sum_byte_record(&bytes)
        });

        // The generator accumulated this while writing, so it is not a figure
        // any parser here produced. A bug the three shapes shared still fails.
        assert_eq!(borrowed, document.field_bytes, "`{name}`: borrowed records read the wrong fields");
        assert_eq!(
            owned_text, document.field_bytes,
            "`{name}`: `TextRecord` disagrees with the borrowed record"
        );
        assert_eq!(
            owned_bytes, document.field_bytes,
            "`{name}`: `ByteRecord` disagrees with the borrowed record"
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn matrix_publishes_pairs_that_read_the_same_documents() {
    for document in &*DOCUMENTS {
        let name = document.name;
        assert_text_record_parity(&document.bytes, Headers::FirstRecord, name);

        let mut text = TextRecord::new();
        let coseva_total = walk_every_front_end(document, |line| {
            line.read_text_record_into(&mut text).expect("record");
            (0..text.len()).fold(0_u64, |total, index| total + text.get(index).map_or(0, str::len) as u64)
        });

        let mut reader = matrix_csv_reader(&document.bytes);
        let mut record = ::csv::StringRecord::new();
        let mut csv_total = 0_u64;
        let mut csv_records = 0_u64;
        while reader.read_record(&mut record).expect("csv record") {
            csv_total += record.iter().map(|f| f.len() as u64).sum::<u64>();
            csv_records += 1;
        }

        let mut reader = matrix_csv_reader(&document.bytes);
        let mut raw = ::csv::ByteRecord::new();
        let mut csv_byte_total = 0_u64;
        while reader.read_byte_record(&mut raw).expect("csv record") {
            csv_byte_total += raw.iter().map(|f| f.len() as u64).sum::<u64>();
        }

        assert_eq!(
            csv_records, document.records as u64,
            "`{name}`: both crates must consume the header and yield the same records"
        );
        assert_eq!(
            csv_total, coseva_total,
            "`{name}`: the published `StringRecord` pair must do the same work"
        );
        assert_eq!(
            csv_byte_total, document.field_bytes,
            "`{name}`: the published `ByteRecord` pair must do the same work"
        );
    }
}

/// The two typed rows the matrix decodes, present in all five documents.
///
/// Gated because the matrix's typed rows need these features while the record
/// rows above need only `std`, and gating the whole file on them would stop a
/// plain `cargo test` checking any of it.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct SerdeRow {
    value: u64,
}

#[cfg(feature = "serde")]
#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn matrix_deserialized_pair_decodes_the_same_values() {
    for document in &*DOCUMENTS {
        let name = document.name;

        let coseva_total = walk_every_front_end(document, |line| {
            let row: SerdeRow = line.deserialized().expect("deserialize");
            row.value
        });

        let mut reader = matrix_csv_reader(&document.bytes);
        let mut csv_total = 0_u64;
        for row in reader.deserialize::<SerdeRow>() {
            csv_total += row.expect("csv deserialize").value;
        }

        assert_eq!(coseva_total, document.value_sum, "`{name}`: deserializing decoded the wrong values");
        assert_eq!(
            csv_total, coseva_total,
            "`{name}`: the published Serde pair must decode the same values"
        );
    }
}

#[cfg(feature = "derive")]
#[derive(coseva::encoding::CsvDecode)]
struct DecodedRow {
    value: u64,
}

/// The decoded shape has no `csv` counterpart, so this holds it against the
/// generator alone. `PERF.md` publishes its numbers, which is reason enough to
/// check it reads what it claims.
#[cfg(feature = "derive")]
#[test]
#[cfg_attr(
    miri,
    ignore = "benchmark corpus breadth runs natively and under cargo careful; miri_unsafe retains compact parser cases"
)]
fn matrix_decoded_shape_decodes_the_same_values() {
    for document in &*DOCUMENTS {
        let total = walk_every_front_end(document, |line| {
            let row: DecodedRow = line.decoded().expect("decode");
            row.value
        });
        assert_eq!(total, document.value_sum, "`{}`: decoding read the wrong values", document.name);
    }
}
