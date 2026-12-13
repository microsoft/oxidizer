// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Coverage-guided and regression tests for the persistent index reader,
//! gated on the `index` feature.
//!
//! Two raw-byte targets, `index_reader_survives_arbitrary_bytes` and
//! `csv_index_build_round_trips`, run as bounded `cargo test` cases.
//!
//! # Bounded by construction
//!
//! A persistent index is self-describing: [`CsvIndexReader::new`] reads the
//! fixed 93-byte header, then requires the file's actual length to fit the
//! record count it stores before doing any count-driven work. Positions are
//! stored in blocks of 64, each a 17-byte header and one to 16 bytes for every
//! later record, plus an 8-byte directory entry per block, so the length must
//! lie between the narrowest and widest blocks the count allows, and the last
//! block, found through the directory, must end exactly where the directory
//! begins. A malformed header claiming a huge count is therefore rejected immediately
//! against the real byte length, never turned into an allocation. Every later
//! operation (`record_offset` / `record_line` / `location`, and `verify`) is a
//! bounded seek-and-read or a streamed hash over that already-validated
//! length. The targets add their own input-size cap as a second guard so a
//! single case can never run long.
//!
//! # Corpus
//!
//! `tests/__fuzz__/<target>/corpus/` is replayed on every `cargo test`. The
//! index-bytes corpus seeds valid indexes (one of several blocks), one with a
//! corrupted entry, and several deliberately malformed headers; the round-trip
//! corpus seeds source documents.

use std::io::Cursor;

use coseva::config::{FormatOptions, Headers, Limits, ParseOptions};
use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};
use coseva::stream::adapters::SliceReader;
use coseva::{Error, ErrorKind, Location};

/// Iterations each bounded `cargo test` run performs on top of the corpus.
const BOUNDED_ITERATIONS: usize = 4096;

/// Largest input a single bounded case will process, a second guard on top of
/// the reader's own length checks so no case runs long.
const MAX_INPUT: usize = 64 * 1024;

macro_rules! bounded {
    () => {
        bolero::check!().with_iterations(BOUNDED_ITERATIONS)
    };
}

/// The persistent-index layout constants the seeds and regressions depend on.
/// These mirror the private constants in `src/index/format.rs`; the regression
/// tests fail loudly if the layout ever drifts from them.
const MAGIC: &[u8; 8] = b"BCSVIDX2";
const FIXED_HEADER_BYTES: usize = 93;
const CHECKSUM_BYTES: usize = 16;
const TRAILER_BYTES: usize = 2 * CHECKSUM_BYTES;
const BLOCK_HEADER_BYTES: usize = 17;
const DIRECTORY_ENTRY_BYTES: usize = 8;

/// Build a valid current-version index for `source` entirely in memory.
fn valid_index(source: &[u8]) -> Vec<u8> {
    let reader = coseva::index::create(Cursor::new(source.to_vec()), Cursor::new(Vec::new()), IndexOptions::default())
        .expect("building an index for benign source cannot fail");
    reader.into_inner().into_inner()
}

fn probe_outcome<T>(result: Result<T, Error>) -> Result<T, (ErrorKind, Location)> {
    result.map_err(|error| (error.kind(), error.location()))
}

/// Drive every stateful reader operation over one candidate index image.
///
/// Never panics for any input: a rejected image returns before the operations
/// run, and every operation returns a `Result`. Determinism of the read
/// operations is asserted so a malformed image yields a stable answer rather
/// than a different one each call.
fn exercise_reader(bytes: &[u8]) {
    let Ok(mut reader) = CsvIndexReader::new(Cursor::new(bytes)) else {
        return;
    };

    // Header-derived accessors never fail once `new` accepted the image.
    let count = reader.len();
    let _ = reader.is_empty();
    let _ = reader.format();
    let _ = reader.limits();
    let source_len = reader.source_len();

    // Query a bounded set of record numbers spanning the valid range and just
    // past it, plus a couple derived from the bytes so the fuzzer can steer.
    let derived = usize::from(bytes.first().copied().unwrap_or(0));
    let clamped_count = usize::try_from(count).unwrap_or(usize::MAX);
    let probes = [
        0usize,
        1,
        clamped_count.saturating_sub(1),
        clamped_count,
        clamped_count.saturating_add(1),
        derived,
    ];

    for &record in &probes {
        let offset = reader.record_offset(record);
        // The same query must give the same answer every time.
        let repeat_offset = reader.record_offset(record);
        // A returned offset must lie inside the indexed source.
        if let Ok(Some(offset_value)) = offset {
            assert!(
                offset_value < source_len,
                "record_offset {offset_value} exceeded source_len {source_len}"
            );
        }
        assert_eq!(
            probe_outcome(repeat_offset),
            probe_outcome(offset),
            "record_offset was not deterministic for {record}"
        );
        assert_eq!(
            probe_outcome(reader.record_line(record)),
            probe_outcome(reader.record_line(record)),
            "record_line must be deterministic"
        );
        assert_eq!(
            probe_outcome(reader.location(record)),
            probe_outcome(reader.location(record)),
            "location must be deterministic"
        );
    }

    // The whole-index checksum, and identity validation against a bounded
    // source. Both are allowed to fail; neither may panic.
    let _ = reader.verify();
    let _ = reader.validate_reader(Cursor::new(bytes));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn index_reader_survives_arbitrary_bytes() {
    bounded!().for_each(|bytes: &[u8]| {
        if bytes.len() > MAX_INPUT {
            return;
        }
        exercise_reader(bytes);
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn csv_index_build_round_trips() {
    bounded!().for_each(|source: &[u8]| {
        if source.len() > MAX_INPUT {
            return;
        }
        for format in [
            FormatOptions::CSV,
            FormatOptions::TSV,
            FormatOptions::MYSQL,
            FormatOptions::COMMENTED_CSV,
        ] {
            let options = IndexOptions::new().format(format);
            let Ok(index) = CsvIndex::build(source, options) else {
                continue;
            };
            let record_count = index.len();

            // Serialize the freshly built index and read it back: a just-built
            // index is always well formed, so `new` and `verify` must accept it.
            let bytes = coseva::index::create(Cursor::new(source), Cursor::new(Vec::new()), options)
                .expect("accepted source must stream into an index")
                .into_inner()
                .into_inner();
            let mut reader = CsvIndexReader::new(Cursor::new(bytes)).expect("a freshly built index must load");
            assert_eq!(
                usize::try_from(reader.len()).unwrap_or(usize::MAX),
                record_count,
                "reader and in-memory index disagree on record count"
            );
            reader.verify().expect("a freshly built index must verify");
            reader
                .validate_reader(Cursor::new(source))
                .expect("a freshly built index must match its own source");

            // Every indexed record has an offset inside the source, agreeing
            // between the in-memory index and the persistent reader.
            for record in 0..record_count {
                let eager = index.record_offset(record);
                let lazy = reader.record_offset(record).expect("offset read");
                assert_eq!(eager, lazy, "eager vs lazy offset differ for {record}");
                assert_eq!(index.record_line(record), reader.record_line(record).expect("line read"));
                assert_eq!(
                    coseva::Location {
                        byte: usize::try_from(eager.expect("indexed offset")).expect("source fits usize"),
                        line: index.record_line(record).expect("indexed line"),
                        record: record as u64,
                        field: 0,
                    },
                    reader.location(record).expect("location read")
                );
                if let Some(offset) = eager {
                    assert!(offset < source.len() as u64);
                }
            }
        }
    });
}

const SAMPLE_SOURCE: &[u8] = b"city,population\nBoston,650706\nDenver,715522\n";

#[test]
fn layout_constants_match_the_written_header() {
    let bytes = valid_index(SAMPLE_SOURCE);
    assert!(bytes.starts_with(MAGIC), "index must begin with the magic");
    assert_eq!(bytes[8..12], 11u32.to_le_bytes(), "current writer must emit version 11");
    // The index is built with headers disabled, so all three physical lines
    // are indexed. They begin at bytes 0, 16 and 30 on lines 1 to 3, so one
    // block holds them: its header, two one-byte offset deltas, then the
    // block's directory entry and the trailer (two checksums).
    let expected = FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES + 2 + DIRECTORY_ENTRY_BYTES + TRAILER_BYTES;
    assert_eq!(bytes.len(), expected, "index layout drifted from constants");
}

#[test]
fn a_valid_index_loads_and_verifies() {
    let bytes = valid_index(SAMPLE_SOURCE);
    let mut reader = CsvIndexReader::new(Cursor::new(bytes)).expect("index must load");
    assert_eq!(reader.len(), 3, "all three records expected");
    reader.verify().expect("index must verify");
    let offset = reader.record_offset(1).expect("record 1 offset").expect("record 1 present");
    assert!(offset < reader.source_len());
    reader
        .validate_reader(Cursor::new(SAMPLE_SOURCE.to_vec()))
        .expect("source must match");
}

#[test]
fn malformed_headers_are_rejected_without_panic() {
    // Empty, too short for a header, wrong magic, unsupported version, and a
    // header whose stored count implies a length far larger than the file.
    let empty: Vec<u8> = Vec::new();
    let short = vec![0u8; FIXED_HEADER_BYTES - 1];

    let mut wrong_magic = valid_index(SAMPLE_SOURCE);
    wrong_magic[0] = b'X';

    let mut wrong_version = valid_index(SAMPLE_SOURCE);
    wrong_version[8..12].copy_from_slice(&999u32.to_le_bytes());

    let mut huge_count = valid_index(SAMPLE_SOURCE);
    // count is the last 8 bytes of the fixed header.
    huge_count[FIXED_HEADER_BYTES - 8..FIXED_HEADER_BYTES].copy_from_slice(&u64::MAX.to_le_bytes());

    for image in [empty, short, wrong_magic, wrong_version, huge_count] {
        // Neither construction nor a full exercise pass may panic, and both
        // index entry points must reject every malformed header.
        exercise_reader(&image);
        let reader_error = CsvIndexReader::new(Cursor::new(image.clone())).expect_err("malformed header must be rejected by reader");
        assert_eq!(
            reader_error.kind(),
            ErrorKind::InvalidIndex,
            "unexpected reader rejection kind: {:?}",
            reader_error.kind()
        );
        let eager_error = CsvIndex::load_from(Cursor::new(image)).expect_err("malformed header must be rejected by CsvIndex::load_from");
        assert_eq!(
            eager_error.kind(),
            ErrorKind::InvalidIndex,
            "unexpected eager rejection kind: {:?}",
            eager_error.kind()
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn bound_reader_randomized_multi_seek_sequences_match_whole_parse() {
    // 195 rows span four 64-record index blocks, so randomized seek orders
    // exercise same-block cache hits, cross-block replacements, backward seeks,
    // repeated seeks to the same record, and out-of-range probes on one
    // reused `BoundReader`.
    let mut source = Vec::new();
    for row in 0..195_u32 {
        let line = if row % 7 == 0 {
            format!("\"row\n{row}\",\"val,{row}\"\n")
        } else {
            format!("row{row},val{row}\n")
        };
        source.extend_from_slice(line.as_bytes());
    }
    let options = IndexOptions::default();
    let expected: Vec<Vec<Vec<u8>>> = {
        let mut parser = SliceReader::with_options(&source, options.format, ParseOptions::new().headers(Headers::None)).unwrap();
        let mut rows = Vec::new();
        while let Some(mut line) = parser.next_line().unwrap() {
            rows.push(line.record().unwrap().iter().map(<[u8]>::to_vec).collect());
        }
        rows
    };
    let index_bytes = coseva::index::create(Cursor::new(&source), Cursor::new(Vec::new()), options)
        .unwrap()
        .into_inner()
        .into_inner();
    let total = expected.len();

    bounded!().for_each(|ops: &[u8]| {
        if ops.is_empty() || ops.len() > 64 {
            return;
        }
        let mut reader = CsvIndexReader::new(Cursor::new(index_bytes.as_slice())).unwrap();
        let mut bound = reader.bind_reader(Cursor::new(source.as_slice())).unwrap();
        for &raw in ops {
            let target = usize::from(raw);
            if target >= total {
                let error = bound.parser_at(target).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::RecordOutOfRange { record: target });
                continue;
            }
            let parser = bound.parser_at(target).unwrap();
            let mut line = parser.next_line().unwrap().unwrap();
            let record = line.record().unwrap();
            let actual: Vec<Vec<u8>> = record.iter().map(<[u8]>::to_vec).collect();
            assert_eq!(actual, expected[target], "record {target} diverged");
            assert_eq!(record.index(), target as u64);
        }
    });
}

#[test]
fn index_reader_honors_a_custom_format() {
    let source = b"a;b\n1;2\n3;4\n";
    let options = IndexOptions::new().format(FormatOptions::SEMICOLON).limits(Limits::DEFAULT);
    let reader = coseva::index::create(Cursor::new(source.to_vec()), Cursor::new(Vec::new()), options).expect("semicolon index builds");
    let bytes = reader.into_inner().into_inner();
    let mut reader = CsvIndexReader::new(Cursor::new(bytes)).expect("loads");
    reader.verify().expect("verifies");
    assert_eq!(reader.format(), FormatOptions::SEMICOLON);
}
