// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Parsing CSV that is *pushed* to you, one arbitrary chunk at a time.
//!
//! `SliceReader` needs the whole input up front and `IoReader` pulls from a
//! `Read`. Neither works when something else owns the read loop and hands you
//! bytes as they arrive: an async socket, a WASM/JS boundary, an FFI callback,
//! or a decompressor emitting output blocks.
//!
//! [`ByteReader`] inverts the control flow. You push whatever bytes you have
//! and walk the completed records through the returned [`ReaderItems`] cursor,
//! borrowing plain fields straight out of the chunk wherever the chunk holds
//! the whole record (and from internal reassembly or reusable parser scratch
//! buffers when a record spans chunks or needs unescaping).

mod common;

use common::{AppError, ResultExt as _};
use coseva::Record;
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::ByteReader;

/// A transport that delivers CSV in chunks we do not control. Note where the
/// splits fall: mid-record, inside a quoted field containing an escaped quote
/// and an embedded newline, and between the CR and LF of a CRLF terminator.
const CHUNKS: &[&[u8]] = &[
    b"sensor,reading,note\r\nrs-1,21.5,ok\r",
    b"\nrs-2,22.0,\"needs ",
    b"attention: \"\"drift\"\"\r\nsince Tuesday\"\r\nrs-3,",
    b"19.75,ok\r\nrs-1,23.5,ok\r\nrs-2,",
    b"24.25,ok",
];

/// Running summary of the readings seen so far.
#[derive(Default)]
struct Readings {
    count: u64,
    sum: f64,
    peak: Option<(String, f64)>,
    notes: u64,
}

impl Readings {
    fn observe(&mut self, record: &Record<'_>) -> Result<(), AppError> {
        let sensor = record
            .get_str(0)
            .context("decoding sensor field as UTF-8")?
            .ok_or("missing required sensor field")
            .context("reading sensor column")?;
        let reading: f64 = record
            .parse(1)
            .context("parsing reading field as f64")?
            .ok_or("missing required reading field")
            .context("reading reading column")?;
        let note = record
            .get_str(2)
            .context("decoding note field as UTF-8")?
            .filter(|note| *note != "ok");

        self.count += 1;
        self.sum += reading;
        if self.peak.as_ref().is_none_or(|(_, best)| reading > *best) {
            self.peak = Some((sensor.to_owned(), reading));
        }
        if let Some(note) = note {
            self.notes += 1;
            // This field was split across two chunks, contains ""
            // escapes and an embedded newline. It is delivered fully
            // unescaped, from the one buffer the reader did have to
            // assemble.
            assert_eq!(note, "needs attention: \"drift\"\r\nsince Tuesday");
            println!("  note on {sensor}: {note:?}");
        }
        Ok(())
    }
}

fn main() -> Result<(), AppError> {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).context("creating push CSV reader")?;
    let mut readings = Readings::default();
    let mut fed = 0usize;

    // The loop is driven by the transport, not by the reader.
    for (i, chunk) in CHUNKS.iter().enumerate() {
        let mut completed = 0;
        let mut items = reader.push(chunk).context(format!("pushing chunk {i}"))?;

        while let Some(mut line) = items.next_line().context(format!("reading completed line from chunk {i}"))? {
            let record = line.record().context(format!("parsing record from chunk {i}"))?;
            readings.observe(&record).context(format!("observing record from chunk {i}"))?;
            completed += 1;
        }
        fed += chunk.len();
        println!("chunk {i}: fed {:2} bytes -> {completed} record(s) completed", chunk.len());
    }

    // Headers are consumed by the reader itself, exactly as `SliceReader` and
    // `IoReader` do, so the records above were only ever data records.
    assert_eq!(reader.header_index("reading"), Some(1));
    let headers: Vec<String> = reader
        .headers()
        .map(|record| record.iter().map(|field| String::from_utf8_lossy(field).into_owned()).collect())
        .unwrap_or_default();

    // The transport hit EOF. `finish` consumes the reader so no further chunks
    // can be pushed and yields any trailing unterminated record.
    let mut tail = 0;
    let mut items = reader.finish().context("finishing push CSV reader at EOF")?;
    while let Some(mut line) = items.next_line().context("reading trailing line at EOF")? {
        let record = line.record().context("parsing trailing record at EOF")?;
        readings.observe(&record).context("observing trailing record at EOF")?;
        tail += 1;
    }
    println!("finish(): {tail} record(s) completed");

    assert_eq!(
        readings.peak.as_ref().map(|(sensor, value)| (sensor.as_str(), value.to_bits())),
        Some(("rs-2", 24.25_f64.to_bits())),
    );
    assert_eq!(readings.notes, 1);

    println!("\nheaders: {headers:?}");
    println!("fed {fed} bytes total across {} chunks", CHUNKS.len());
    let mean = readings.sum / f64::from(u32::try_from(readings.count).unwrap_or(u32::MAX));
    println!("{} readings, mean {mean:.3}", readings.count);
    if let Some((sensor, reading)) = readings.peak {
        println!("peak: {sensor} at {reading}");
    }
    println!("{} reading(s) carried a note", readings.notes);
    Ok(())
}
