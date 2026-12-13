// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Splitting output into size-bounded files, and resuming an existing one.
//!
//! Export workflows that split a bounded batch or resume an existing file:
//!
//!   * The consumer prefers size-bounded shards — an upload target, a partition,
//!     or a spreadsheet that degrades past a certain file size.
//!     [`encode_to_segments`] takes a `max_bytes` rollover threshold, starts a
//!     new file before a record would push the current segment past it, and
//!     repeats the header row in every part so each segment is a valid document
//!     on its own. Records are never split across segments, so a single
//!     oversized record (together with its header row, when headers are enabled)
//!     is written intact into its own segment even if that exceeds `max_bytes`.
//!   * The export is incremental — a nightly job appending to yesterday's
//!     file. [`encode_append_path`] continues an existing document without
//!     writing a second header row.
//!
//! Requires the `derive` feature.
//! Run with: `cargo run --example split_and_append --features derive`

mod common;

use std::path::{Path, PathBuf};
use std::{fs, io};

use common::{AppError, ResultExt as _};
use coseva::config::{EmitOptions, FormatOptions, ParseOptions};
use coseva::encoding::CsvEncode;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use coseva::{encode_append_path, encode_to_path, encode_to_segments};

#[derive(CsvEncode)]
struct Event {
    id: u32,
    kind: &'static str,
    payload: &'static str,
}

fn main() -> Result<(), AppError> {
    let dir = tempfile::tempdir().context("creating temporary directory")?;

    let segments = split(dir.path()).context("splitting events into segments")?;
    verify(&segments).context("verifying written segments")?;
    append(dir.path()).context("appending to an existing CSV file")?;

    Ok(())
}

fn events(count: u32) -> impl Iterator<Item = Event> {
    (0..count).map(|id| Event {
        id,
        kind: if id % 3 == 0 { "click" } else { "view" },
        payload: "some, quoted payload",
    })
}

/// One call, as many files as the rollover threshold requires.
fn split(dir: &Path) -> Result<Vec<PathBuf>, AppError> {
    println!("== splitting ==");

    // The namer is called with a zero-based segment number and returns the
    // path for that part, so numbering, padding, and directory layout are
    // yours rather than the library's.
    let namer = |segment: usize| dir.join(format!("events-{segment:03}.csv"));

    // `max_bytes` is a rollover threshold, not a hard cut: a record is never
    // split across segments, so a record that would push a non-empty segment
    // past 4096 bytes starts the next one, while a single oversized record
    // (plus its header row) can exceed `max_bytes` rather than being split.
    let segments = encode_to_segments(4096, events(500), FormatOptions::CSV, EmitOptions::new(), namer)
        .context("encoding events into size-bounded segments")?;

    for path in &segments {
        let len = fs::metadata(path)
            .context(format!("reading metadata for segment {}", path.display()))?
            .len();
        println!("  {} ({len} bytes)", path.file_name().unwrap_or_default().to_string_lossy());
    }
    println!();
    Ok(segments)
}

/// Each part stands alone.
fn verify(segments: &[PathBuf]) -> Result<(), AppError> {
    println!("== each segment is a valid document ==");
    let mut total = 0;
    for path in segments {
        let bytes = fs::read(path).context(format!("reading segment {}", path.display()))?;
        let mut parser =
            SliceReader::<Csv>::new(&bytes, ParseOptions::new()).context(format!("creating CSV reader for segment {}", path.display()))?;

        // The header row is repeated in every segment, so name-based lookup
        // works in each one without stitching them back together.
        let header = parser
            .headers()
            .context(format!("reading headers from segment {}", path.display()))?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("segment {} is missing a header row", path.display()),
                )
            })
            .context("validating segment header row")?
            .clone();
        let mut count = 0usize;
        for record in parser.byte_records() {
            _ = record.context(format!("decoding record from segment {}", path.display()))?;
            count += 1;
        }
        total += count;
        println!(
            "  {}: header {:?}, {count} records",
            path.file_name().unwrap_or_default().to_string_lossy(),
            header
                .iter()
                .map(|field| String::from_utf8_lossy(field).into_owned())
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(total, 500);
    println!("  {total} records across {} segments", segments.len());
    println!();
    Ok(())
}

/// Continuing a document written earlier.
fn append(dir: &Path) -> Result<(), AppError> {
    println!("== appending ==");
    let path = dir.join("rolling.csv");

    // The first write creates the file and its header row.
    encode_to_path(&path, events(3), FormatOptions::CSV, EmitOptions::new())
        .context(format!("writing initial CSV file {}", path.display()))?;
    print!(
        "{}",
        fs::read_to_string(&path).context(format!("reading initial CSV file {}", path.display()))?
    );

    // Later writes continue it. No second header row is emitted, so the file
    // stays a single valid document.
    encode_append_path(&path, events(2), FormatOptions::CSV, EmitOptions::new())
        .context(format!("appending records to {}", path.display()))?;

    let bytes = fs::read(&path).context(format!("reading appended CSV file {}", path.display()))?;
    let mut parser = SliceReader::<Csv>::new(&bytes, ParseOptions::new()).context("creating CSV reader for appended file")?;
    _ = parser.headers().context("reading appended file headers")?;
    let mut appended_records = 0usize;
    for record in parser.byte_records() {
        _ = record.context("decoding record from appended file")?;
        appended_records += 1;
    }
    println!("  after appending: {appended_records} records total");
    println!(
        "  header rows in the file: {}",
        fs::read_to_string(&path)
            .context(format!("reading appended CSV text from {}", path.display()))?
            .lines()
            .filter(|line| line.starts_with("id,kind"))
            .count()
    );
    println!();
    Ok(())
}
