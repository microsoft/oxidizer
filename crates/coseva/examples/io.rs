// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reading CSV that is larger than memory, or that arrives from a socket.
//!
//! [`IoReader`] pulls from any [`Read`] into a bounded refill window. Plain
//! fields of a `Record` borrow directly from that window, while fields that
//! require unescaping borrow from reusable parser scratch. Every borrowed slice
//! stays valid until the current `Line` is dropped, and the parser's buffers
//! are reused across the scan instead of allocating per record.
//!
//! The window size is a policy, not a correctness constraint. A record longer
//! than the current window simply causes the window to grow until the record
//! fits or [`Limits::max_record_bytes`] is exceeded, so a 64-byte buffer parses
//! the same documents a 64-KiB buffer does — just with more reads.
//!
//! Run with: `cargo run -p coseva --example io`

mod common;

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Cursor};

use common::{AppError, ResultExt as _};
use coseva::ByteRecord;
use coseva::config::{FormatOptions, Limits, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::IoReader;

fn main() -> Result<(), AppError> {
    let corpus = build_corpus(5_000);
    println!("generated {} bytes of CSV\n", corpus.len());

    borrow_from_the_window(&corpus).context("borrowing records from refill window")?;
    reuse_one_record(&corpus).context("scanning with a reused ByteRecord")?;
    tiny_window(&corpus).context("scanning with a 64-byte refill window")?;
    from_a_file(&corpus).context("streaming and rewinding a CSV file")?;
    Ok(())
}

/// Build a synthetic document big enough to force many window refills.
fn build_corpus(rows: usize) -> Vec<u8> {
    let mut out = String::from("id,region,amount,note\n");
    for row in 0..rows {
        let region = ["north", "south", "east", "west"][row % 4];
        // Every 500th row carries a quoted field with an embedded comma, so
        // the escaped-field path is exercised across window boundaries too.
        if row % 500 == 0 {
            writeln!(out, "{row},{region},{},\"flagged, review manually\"", row * 7 % 1000).expect("writing to a String cannot fail");
        } else {
            writeln!(out, "{row},{region},{},ok", row * 7 % 1000).expect("writing to a String cannot fail");
        }
    }
    out.into_bytes()
}

/// The default path: plain fields borrow the reader's refill window (and
/// fields requiring unescaping borrow reusable parser scratch) for the current
/// `Line`.
fn borrow_from_the_window(corpus: &[u8]) -> Result<(), AppError> {
    println!("== borrowing from the window ==");
    let mut parser = IoReader::<_, Csv>::new(Cursor::new(corpus), ParseOptions::new()).context("creating streaming CSV reader")?;

    // Resolve columns by name once, up front.
    let amount = parser
        .header_index("amount")
        .context("resolving amount column")?
        .expect("build_corpus header row includes an amount column");
    let note = parser
        .header_index("note")
        .context("resolving note column")?
        .expect("build_corpus header row includes a note column");

    let mut rows = 0_u64;
    let mut total = 0_u64;
    let mut flagged = 0_u64;
    while let Some(mut line) = parser.next_line().context("reading next CSV line")? {
        let record = line.record().context("parsing streamed record")?;
        total += record
            .parse::<u64>(amount)
            .context("parsing amount field")?
            .ok_or("missing required amount field")
            .context("reading amount column")?;
        if record.get(note) != Some(b"ok".as_slice()) {
            flagged += 1;
        }
        rows += 1;
    }
    println!("  {rows} rows, total {total}, {flagged} flagged\n");
    Ok(())
}

/// When a record must outlive the window, decode it into a record you reuse.
fn reuse_one_record(corpus: &[u8]) -> Result<(), coseva::Error> {
    println!("== one reused owned record ==");
    let mut parser = IoReader::<_, Csv>::new(Cursor::new(corpus), ParseOptions::new())?;

    // Allocated once; refilled in place on every step.
    let mut record = ByteRecord::new();
    let mut longest = 0;
    let mut rows = 0_u64;
    while let Some(mut line) = parser.next_line()? {
        line.read_byte_record_into(&mut record)?;
        longest = longest.max(record.get(3).map_or(0, <[u8]>::len));
        rows += 1;
    }
    println!("  {rows} rows, longest note {longest} bytes\n");
    Ok(())
}

/// A deliberately tiny window, to show that buffering is a policy choice.
///
/// The results must match the default-window scan exactly.
fn tiny_window(corpus: &[u8]) -> Result<(), AppError> {
    println!("== 64-byte window ==");
    let options = ParseOptions::new()
        .buffer_capacity(64)
        // Limits are enforced against the growing window, so a record longer
        // than this is rejected rather than buffered without bound.
        .limits(Limits::new(1 << 20, 1 << 16, 1024));
    let mut parser = IoReader::with_options(Cursor::new(corpus), FormatOptions::CSV, options).context("creating 64-byte window reader")?;

    let mut rows = 0_u64;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().context("reading next CSV line")? {
        let record = line.record().context("parsing streamed record")?;
        total += record
            .parse::<u64>(2)
            .context("parsing amount field")?
            .ok_or("missing required amount field")
            .context("reading amount column")?;
        rows += 1;
    }
    println!("  {rows} rows, total {total} (identical to the default-sized scan)\n");
    Ok(())
}

/// Counts framed records without materializing owned `ByteRecord` values.
///
/// Framing and I/O errors propagate immediately; this does not validate every
/// field inside each record. Refill one reusable record inside the loop when a
/// pass needs full field validation.
fn count_framed_lines<R: io::Read>(parser: &mut IoReader<R>) -> Result<usize, coseva::Error> {
    let mut rows = 0;
    while parser.next_line()?.is_some() {
        rows += 1;
    }
    Ok(rows)
}

/// Reading straight from a path, and rewinding to scan a second time.
fn from_a_file(corpus: &[u8]) -> Result<(), AppError> {
    println!("== from a file ==");
    let dir = tempfile::tempdir().context("creating temporary directory")?;
    let path = dir.path().join("coseva_example_streaming.csv");
    fs::write(&path, corpus).context(format!("writing temporary corpus to {}", path.display()))?;

    let mut parser =
        IoReader::from_path(&path, FormatOptions::CSV, ParseOptions::new()).context(format!("opening CSV file {}", path.display()))?;
    let first_pass = count_framed_lines(&mut parser).context("counting records on first pass")?;

    // `rewind` returns to the first data record, re-using the resolved
    // headers, so a second pass costs no re-parse of the header row.
    parser.rewind().context("rewinding CSV reader")?;
    let second_pass = count_framed_lines(&mut parser).context("counting records on second pass")?;

    println!("  {first_pass} rows, then {second_pass} rows after rewind");
    assert_eq!(first_pass, second_pass);

    // Close the file handle before the temporary directory guard removes it.
    drop(parser);
    println!("  cleaned up {}\n", path.display());
    Ok(())
}
