// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Random access into a CSV file.
//!
//! CSV has no record index, so "give me record 4,000,000" normally means
//! scanning from the top — and quoting means you cannot even seek to a newline
//! and trust it, because that newline may be inside a field. A [`CsvIndex`]
//! is built once by a full scan, records the byte offset and line of every
//! record, and can be persisted next to the file. After that, jumping to any
//! record is a seek.
//!
//! This is the right shape for a file that is read many times: a report tool,
//! a paging UI, or anything sampling rows out of order.
//!
//! The index is built with no header handling, so record 0 is the header row
//! if the document has one.
//!
//! Requires the `index` feature.
//! Run with: `cargo run --example indexed --features index`

mod common;

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use common::{AppError, ResultExt as _};
use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions, create_path};

fn main() -> Result<(), AppError> {
    let dir = tempfile::tempdir().context("creating temporary directory")?;
    let path = dir.path().join("coseva_example_indexed.csv");
    let index_path = dir.path().join("coseva_example_indexed.idx");
    let streamed_index_path = dir.path().join("coseva_example_streamed.idx");
    write_corpus(&path).context(format!("writing indexed corpus to {}", path.display()))?;

    let index = in_memory(&path).context("building in-memory CSV index")?;
    random_access(&index, &path).context("seeking records through in-memory CsvIndex")?;
    build_and_persist(&path, &index_path, &streamed_index_path).context("building and persisting CSV indexes")?;
    from_disk(&streamed_index_path, &path).context("seeking records through on-disk CsvIndexReader")?;
    staleness(&index, &path).context("checking index staleness detection")?;

    Ok(())
}

/// A file worth indexing, including quoted fields with embedded newlines so
/// that seeking to a `\n` would land in the middle of a record.
fn write_corpus(path: &Path) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    writeln!(file, "id,name,note")?;
    for id in 0..1000 {
        if id % 250 == 0 {
            writeln!(file, "{id},row-{id},\"a note\nspanning two lines\"")?;
        } else {
            writeln!(file, "{id},row-{id},plain")?;
        }
    }
    file.flush()
}

/// Indexing bytes already in memory.
fn in_memory(path: &Path) -> Result<CsvIndex, AppError> {
    println!("== building ==");
    let source = fs::read(path).context(format!("reading corpus from {}", path.display()))?;

    // `IndexOptions` carries the format and limits used for the scan. They are
    // stored in the index and reused when it hands you a parser, so a seek can
    // never be interpreted with a different dialect than the scan used.
    let index = CsvIndex::build(&source, IndexOptions::default()).context("building CsvIndex in memory")?;
    println!("  indexed {} records (record 0 is the header row)", index.len());
    println!("  scan limits stored with it: {:?}", index.limits());
    println!();
    Ok(index)
}

/// Jumping straight to a record.
fn random_access(index: &CsvIndex, path: &Path) -> Result<(), AppError> {
    println!("== random access ==");
    for record_number in [1_usize, 251, 1000] {
        // `parser_at_path` opens the file and positions it, so the parser
        // starts at the record you asked for rather than at the top. It checks
        // index integrity and file length rather than full content identity;
        // when the source may be modified in place, call `validate_reader` and
        // `parser_at_reader` on the same open handle (see `staleness` below).
        let mut parser = index
            .parser_at_path(path, record_number)
            .context(format!("seeking to record {record_number} in {}", path.display()))?;
        let mut line = parser
            .next_line()
            .context(format!("reading indexed record {record_number}"))?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("indexed record {record_number} missing from {}", path.display()),
                )
            })
            .context("locating indexed record")?;
        let record = line.record().context(format!("parsing indexed record {record_number}"))?;
        println!(
            "  record {record_number:>4} at byte {:>6}, source line {:>4}: {:?}",
            index.record_offset(record_number).unwrap_or(0),
            index.record_line(record_number).unwrap_or(0),
            record.get_str(1).context("decoding indexed name field")?
        );
    }

    // The line number is the physical line in the file. It diverges from the
    // record number precisely because of those multi-line quoted fields —
    // which is why guessing offsets from newlines does not work.
    println!(
        "  the last record is number {} but sits on line {:?}",
        index.len() - 1,
        index.record_line(index.len() - 1)
    );

    // Out-of-range lookups are reported, not guessed at.
    println!("  offset of a record past the end: {:?}", index.record_offset(index.len()));
    println!();
    Ok(())
}

/// Building to disk: in-memory index vs constant-memory streaming.
fn build_and_persist(path: &Path, index_path: &Path, streamed_index_path: &Path) -> Result<(), AppError> {
    println!("== persisting ==");

    // `build_path` streams the source from disk, materializes the full
    // `CsvIndex` in memory, and saves it to `index_path` once the scan
    // finishes.
    let built = CsvIndex::build_path(path, index_path, IndexOptions::default())
        .context(format!("building and saving index at {}", index_path.display()))?;
    let index_len = fs::metadata(index_path)
        .context(format!("reading metadata for {}", index_path.display()))?
        .len();
    let source_len = fs::metadata(path)
        .context(format!("reading metadata for {}", path.display()))?
        .len();
    println!("  {index_len} bytes of index for {source_len} bytes of CSV");

    // `load` brings a persisted index back; `save` writes one you already have.
    let reloaded = CsvIndex::load(index_path).context(format!("reloading index from {}", index_path.display()))?;
    assert_eq!(reloaded.len(), built.len());
    println!("  reloaded {} records without rescanning the CSV", reloaded.len());

    // `create_path` streams both the source and the index blocks directly to
    // disk in constant memory, returning a lazy `CsvIndexReader<File>` when
    // even the index itself should not be materialized in RAM.
    let streamed = create_path(path, streamed_index_path, IndexOptions::default())
        .context(format!("streaming index directly to {}", streamed_index_path.display()))?;
    assert_eq!(streamed.len(), built.len() as u64);
    println!("  streamed {} records directly to disk via create_path", streamed.len());
    println!();
    Ok(())
}

/// Reading the index without loading all of it into memory.
fn from_disk(index_path: &Path, path: &Path) -> Result<(), AppError> {
    println!("== lazy index reader ==");

    // `CsvIndex` materializes the whole location table, a few bytes per record.
    // `CsvIndexReader` leaves it on disk and reads one position per lookup, so
    // random access over a billion-record source costs constant memory.
    let mut reader = CsvIndexReader::open(index_path).context(format!("opening index {}", index_path.display()))?;
    println!(
        "  {} records; offset of record 500 is {:?}",
        reader.len(),
        reader.record_offset(500).context("reading offset of record 500")?
    );

    // As with `CsvIndex::parser_at_path`, this verifies index integrity and
    // file length only; use `validate_reader` and `parser_at_reader` on a
    // single open handle when full source identity must be checked.
    let mut parser = reader
        .parser_at_path(path, 500)
        .context(format!("seeking to record 500 in {}", path.display()))?;
    let mut line = parser
        .next_line()
        .context("reading record 500 from lazy index reader")?
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("indexed record 500 missing from {}", path.display()),
            )
        })
        .context("locating record 500")?;
    println!(
        "  record 500: {:?}",
        line.record()
            .context("parsing record 500")?
            .get_str(1)
            .context("decoding record 500 name field")?
    );

    // Opening checks the header and length. The first parser verified the
    // whole index, which reads every position; `verify` checks it again.
    reader.verify().context("verifying on-disk index checksums")?;
    println!("  checksum verified");
    println!();
    Ok(())
}

/// An index is only valid for the bytes it was built from.
fn staleness(index: &CsvIndex, path: &Path) -> Result<(), AppError> {
    println!("== staleness ==");

    // Validation compares length and content hash, so a file that changed
    // under you is reported rather than silently yielding the wrong records.
    let source = fs::read(path).context(format!("reading corpus from {}", path.display()))?;
    println!("  matches the source: {}", index.validate_source(&source).is_ok());

    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .context(format!("opening {} for append", path.display()))?;
    writeln!(file, "1000,row-1000,appended").context("appending extra row to corpus")?;
    file.flush().context("flushing appended corpus")?;
    drop(file);

    // `validate_reader` does the same check by streaming, without holding the
    // source in memory.
    let file = fs::File::open(path).context(format!("reopening {} for validation", path.display()))?;
    match index.validate_reader(file) {
        Ok(()) => println!("  still matches (unexpected)"),
        Err(error) => println!("  after appending: {:?}", error.kind()),
    }
    println!();
    Ok(())
}
