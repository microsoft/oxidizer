// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Split-at-every-boundary differential tests for the incremental parsers.
//!
//! [`SliceReader`] sees a whole document at once and serves as the reference.
//! The streaming and push readers see the document in pieces, so chunk
//! boundaries can bisect quoted fields, escaped quotes, `\r\n` pairs, and
//! multi-byte input. The tests below feed straddle-hostile documents split at
//! every byte position and assert that the incremental readers produce the
//! same `Event::Record` byte content and the same failure kind, full location,
//! and field name as the whole-slice reference.
//!
//! `differential.rs` covers random inputs at a handful of chunk sizes. This
//! file is the complement: hand-picked documents where the interesting split
//! points are, exercised exhaustively.

use std::io::{self, Read};
use std::ops::ControlFlow;

use coseva::config::{FormatOptions, Headers, ParseOptions, RecordEnding, Recovery, Syntax};
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, Error, ErrorKind, Location, TextRecord};

/// One observable parser event, comparable across the three parsers.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Record(Vec<Vec<u8>>),
    Failure {
        kind: ErrorKind,
        location: Location,
        field_name: Option<String>,
    },
    End,
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn failure(error: &Error) -> Event {
    Event::Failure {
        kind: error.kind(),
        location: error.location(),
        field_name: error.field_name().map(str::to_owned),
    }
}

/// The reference: parse the whole document from a slice.
fn slice_events(input: &[u8], format: FormatOptions) -> Vec<Event> {
    let mut parser = SliceReader::with_options(input, format, options()).expect("valid configuration");
    let mut events = Vec::new();
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => match line.record() {
                Ok(record) => {
                    events.push(Event::Record(record.iter().map(<[u8]>::to_vec).collect()));
                }
                Err(error) => {
                    events.push(failure(&error));
                    return events;
                }
            },
            Ok(None) => {
                events.push(Event::End);
                return events;
            }
            Err(error) => {
                events.push(failure(&error));
                return events;
            }
        }
    }
}

/// A reader that hands out one queued chunk per `read` call.
///
/// Empty chunks are dropped rather than returned: `Ok(0)` from a `Read` means
/// end of input, so returning one mid-stream would be a contract violation
/// rather than a parser test.
struct ChunkReader {
    chunks: Vec<Vec<u8>>,
    index: usize,
    offset: usize,
}

impl ChunkReader {
    fn new(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            chunks: chunks.into_iter().filter(|chunk| !chunk.is_empty()).collect(),
            index: 0,
            offset: 0,
        }
    }
}

impl Read for ChunkReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.index >= self.chunks.len() {
            return Ok(0);
        }
        let chunk = &self.chunks[self.index][self.offset..];
        let taken = chunk.len().min(buf.len());
        buf[..taken].copy_from_slice(&chunk[..taken]);
        self.offset += taken;
        if self.offset == self.chunks[self.index].len() {
            self.index += 1;
            self.offset = 0;
        }
        Ok(taken)
    }
}

fn streaming_events(chunks: Vec<Vec<u8>>, format: FormatOptions, capacity: usize) -> Vec<Event> {
    let mut parser =
        IoReader::with_options(ChunkReader::new(chunks), format, options().buffer_capacity(capacity)).expect("valid configuration");
    let mut record = ByteRecord::new();
    let mut events = Vec::new();
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => match line.read_byte_record_into(&mut record) {
                Ok(()) => events.push(Event::Record(record.iter().map(<[u8]>::to_vec).collect())),
                Err(error) => {
                    events.push(failure(&error));
                    return events;
                }
            },
            Ok(None) => {
                events.push(Event::End);
                return events;
            }
            Err(error) => {
                events.push(failure(&error));
                return events;
            }
        }
    }
}

/// Replay `chunks` through a `ByteReader`, converting each slice into the
/// caller's chunk representation `B`.
fn byte_reader_events<'a, B: AsRef<[u8]>>(
    chunks: &[&'a [u8]],
    format: FormatOptions,
    mut make_chunk: impl FnMut(&'a [u8]) -> B,
) -> Vec<Event> {
    let mut parser = ByteReader::with_options(format, options()).expect("valid configuration");
    let mut record = ByteRecord::new();
    let mut events = Vec::new();

    for &bytes in chunks {
        match parser.push(make_chunk(bytes)) {
            Ok(mut items) => {
                if drain_items(&mut items, &mut events, &mut record).is_break() {
                    return events;
                }
            }
            Err(error) => {
                events.push(failure(&error));
                return events;
            }
        }
    }

    match parser.finish() {
        Ok(mut items) => {
            if drain_items(&mut items, &mut events, &mut record).is_continue() {
                events.push(Event::End);
            }
        }
        Err(error) => {
            events.push(failure(&error));
        }
    }
    events
}

/// Replay `chunks` through a `ByteReader` using owned `Vec<u8>` chunks.
fn push_events(chunks: &[&[u8]], format: FormatOptions) -> Vec<Event> {
    byte_reader_events(chunks, format, <[u8]>::to_vec)
}

/// Drain every record a `ReaderItems` session can produce.
///
/// Returns `ControlFlow::Break(())` once a failure has been recorded so the
/// caller stops offering chunks.
fn drain_items<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B>, events: &mut Vec<Event>, record: &mut ByteRecord) -> ControlFlow<()> {
    loop {
        match items.next_line() {
            Ok(Some(mut line)) => match line.read_byte_record_into(record) {
                Ok(()) => {
                    events.push(Event::Record(record.iter().map(<[u8]>::to_vec).collect()));
                }
                Err(error) => {
                    events.push(failure(&error));
                    return ControlFlow::Break(());
                }
            },
            Ok(None) => return ControlFlow::Continue(()),
            Err(error) => {
                events.push(failure(&error));
                return ControlFlow::Break(());
            }
        }
    }
}

/// Replay `chunks` through a `ByteReader` using borrowed `&[u8]` chunks.
fn chunk_events(chunks: &[&[u8]], format: FormatOptions) -> Vec<Event> {
    byte_reader_events(chunks, format, |bytes| bytes)
}

/// Documents chosen so that some split point falls in a hazardous place.
fn corpus() -> Vec<&'static [u8]> {
    vec![
        b"",
        b"\n",
        b"\r\n",
        b"\r",
        b"\n\n",
        b"a\n",
        b"a\r\n",
        b"a,b\r\nc,d",
        b"\"a\"",
        b"\"a,b\"\n",
        b"\"a\nb\"\n",
        b"\"a\r\nb\"\n",
        b"\"a\"\"b\",c\n",
        b"\"\"\"\"\n",
        b"\xEF\xBB\xBFa,b\n",
        b"\xEF\xBB\xBF",
        b"a,b\nc,d,e\n",
        b"\"unterminated",
        b"\"closed\"x\n",
        b"a\"b\n",
        b"a,\"b\nc\",d\ne,f\n",
        b"\"quoted, field\",\"with \"\"quotes\"\"\",plain\n",
    ]
}

fn formats() -> [FormatOptions; 2] {
    [
        FormatOptions::CSV,
        FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
    ]
}

#[test]
fn streaming_split_at_every_boundary_matches_slice() {
    for &input in &corpus() {
        for format in formats() {
            let expected = slice_events(input, format);
            for split in 0..=input.len() {
                let chunks = vec![input[..split].to_vec(), input[split..].to_vec()];
                // Tiny capacities force compaction and window growth on almost
                // every byte, so a mis-rebased offset would surface here.
                for capacity in [1_usize, 2, 3, 8, 64] {
                    assert_eq!(
                        streaming_events(chunks.clone(), format, capacity),
                        expected,
                        "streaming split={split} capacity={capacity} input={:?}",
                        String::from_utf8_lossy(input)
                    );
                }
            }
        }
    }
}

#[test]
fn push_split_at_every_boundary_matches_slice() {
    for &input in &corpus() {
        for format in formats() {
            let expected = slice_events(input, format);
            for split in 0..=input.len() {
                let chunks: [&[u8]; 2] = [&input[..split], &input[split..]];
                assert_eq!(
                    push_events(&chunks, format),
                    expected,
                    "push split={split} input={:?}",
                    String::from_utf8_lossy(input)
                );
            }
        }
    }
}

#[test]
fn push_three_way_split_matches_slice() {
    let max_len = if cfg!(miri) { 8 } else { 24 };
    for &input in &corpus() {
        if input.len() > max_len {
            continue;
        }
        for format in formats() {
            let expected = slice_events(input, format);
            for first in 0..=input.len() {
                for second in first..=input.len() {
                    let chunks: [&[u8]; 3] = [&input[..first], &input[first..second], &input[second..]];
                    assert_eq!(
                        push_events(&chunks, format),
                        expected,
                        "push splits={first},{second} input={:?}",
                        String::from_utf8_lossy(input)
                    );
                }
            }
        }
    }
}

#[test]
fn one_byte_at_a_time_matches_slice() {
    for &input in &corpus() {
        for format in formats() {
            let expected = slice_events(input, format);
            let dripped: Vec<Vec<u8>> = input.iter().map(|&byte| vec![byte]).collect();
            assert_eq!(
                streaming_events(dripped, format, 1),
                expected,
                "streaming drip input={:?}",
                String::from_utf8_lossy(input)
            );
            let borrowed: Vec<&[u8]> = input.chunks(1).collect();
            assert_eq!(
                push_events(&borrowed, format),
                expected,
                "push drip input={:?}",
                String::from_utf8_lossy(input)
            );
        }
    }
}

#[test]
fn chunk_split_at_every_boundary_matches_slice() {
    for &input in &corpus() {
        for format in formats() {
            let expected = slice_events(input, format);
            for split in 0..=input.len() {
                let chunks: [&[u8]; 2] = [&input[..split], &input[split..]];
                assert_eq!(
                    chunk_events(&chunks, format),
                    expected,
                    "chunk split={split} input={:?}",
                    String::from_utf8_lossy(input)
                );
            }
        }
    }
}

#[test]
fn chunk_three_way_split_matches_slice() {
    let max_len = if cfg!(miri) { 8 } else { 24 };
    for &input in &corpus() {
        if input.len() > max_len {
            continue;
        }
        for format in formats() {
            let expected = slice_events(input, format);
            for first in 0..=input.len() {
                for second in first..=input.len() {
                    let chunks: [&[u8]; 3] = [&input[..first], &input[first..second], &input[second..]];
                    assert_eq!(
                        chunk_events(&chunks, format),
                        expected,
                        "chunk splits={first},{second} input={:?}",
                        String::from_utf8_lossy(input)
                    );
                }
            }
        }
    }
}

#[test]
fn chunk_one_byte_at_a_time_matches_slice() {
    for &input in &corpus() {
        for format in formats() {
            let expected = slice_events(input, format);
            let borrowed: Vec<&[u8]> = input.chunks(1).collect();
            assert_eq!(
                chunk_events(&borrowed, format),
                expected,
                "chunk drip input={:?}",
                String::from_utf8_lossy(input)
            );
        }
    }
}

/// The fields of one record read by a direct route, or `None` at the end.
type Direct = Result<Option<Vec<Vec<u8>>>, Error>;

fn owned_fields(read: Result<bool, Error>, record: &ByteRecord) -> Direct {
    Ok(read?.then(|| record.iter().map(<[u8]>::to_vec).collect()))
}

fn text_fields(read: Result<bool, Error>, record: &TextRecord) -> Direct {
    Ok(read?.then(|| record.into_iter().map(|field| field.as_bytes().to_vec()).collect()))
}

/// Read every record through one of the routes that bypass the lending view.
fn direct_events(
    chunks: Vec<Vec<u8>>,
    format: FormatOptions,
    capacity: usize,
    mut read: impl FnMut(&mut IoReader<ChunkReader>) -> Direct,
) -> Vec<Event> {
    let mut parser =
        IoReader::with_options(ChunkReader::new(chunks), format, options().buffer_capacity(capacity)).expect("valid configuration");
    let mut events = Vec::new();
    loop {
        match read(&mut parser) {
            Ok(Some(fields)) => events.push(Event::Record(fields)),
            Ok(None) => {
                events.push(Event::End);
                return events;
            }
            Err(error) => {
                events.push(failure(&error));
                return events;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum DirectMode {
    Bytes,
    Text,
}

fn drain_direct<B: AsRef<[u8]>>(
    items: &mut ReaderItems<'_, B>,
    mode: DirectMode,
    record: &mut ByteRecord,
    text: &mut TextRecord,
    events: &mut Vec<Event>,
) -> ControlFlow<()> {
    loop {
        let step = match mode {
            DirectMode::Bytes => owned_fields(items.read_byte_record_into(record), record),
            DirectMode::Text => text_fields(items.read_text_record_into(text), text),
        };
        match step {
            Ok(Some(fields)) => events.push(Event::Record(fields)),
            Ok(None) => return ControlFlow::Continue(()),
            Err(error) => {
                events.push(failure(&error));
                return ControlFlow::Break(());
            }
        }
    }
}

/// Replay `chunks` through a `ByteReader`, draining each session through one of
/// the routes that bypass the lending view.
fn push_direct_events(chunks: &[Vec<u8>], format: FormatOptions, mode: DirectMode) -> Vec<Event> {
    let mut parser = ByteReader::with_options(format, options()).expect("valid configuration");
    let mut record = ByteRecord::new();
    let mut text = TextRecord::new();
    let mut events = Vec::new();
    for bytes in chunks {
        match parser.push(bytes.as_slice()) {
            Ok(mut items) => {
                if drain_direct(&mut items, mode, &mut record, &mut text, &mut events).is_break() {
                    return events;
                }
            }
            Err(error) => {
                events.push(failure(&error));
                return events;
            }
        }
    }
    match parser.finish() {
        Ok(mut items) => {
            if drain_direct(&mut items, mode, &mut record, &mut text, &mut events).is_continue() {
                events.push(Event::End);
            }
        }
        Err(error) => {
            events.push(failure(&error));
        }
    }
    events
}

/// Split `input` at `split`, then serve each side at most `size` bytes per
/// read.
fn capped_chunks(input: &[u8], split: usize, size: usize) -> Vec<Vec<u8>> {
    input[..split]
        .chunks(size)
        .chain(input[split..].chunks(size))
        .map(<[u8]>::to_vec)
        .collect()
}

/// Assert every incremental read route agrees with the slice parser however
/// `input` is cut into reads.
fn assert_reads_match_slice(input: &[u8], format: FormatOptions) {
    let expected = slice_events(input, format);
    for size in 1..=input.len().max(1) {
        // Miri keeps every split and reader route with single-byte, paired, and complete reads.
        if cfg!(miri) && ![1, 2, input.len().max(1)].contains(&size) {
            continue;
        }
        for split in 0..=input.len() {
            let chunks = capped_chunks(input, split, size);
            let context = format!("size={size} split={split} input={:?}", String::from_utf8_lossy(input));
            let mut record = ByteRecord::new();
            let mut text = TextRecord::new();
            for capacity in [1_usize, 2, 64] {
                // Miri pairs read sizes with capacities instead of repeating their product.
                if cfg!(miri) && capacity != (if size <= 2 { size } else { 64 }) {
                    continue;
                }
                assert_eq!(
                    streaming_events(chunks.clone(), format, capacity),
                    expected,
                    "lending capacity={capacity} {context}"
                );
                assert_eq!(
                    direct_events(chunks.clone(), format, capacity, |parser| {
                        owned_fields(parser.read_byte_record_into(&mut record), &record)
                    }),
                    expected,
                    "owned capacity={capacity} {context}"
                );
                assert_eq!(
                    direct_events(chunks.clone(), format, capacity, |parser| {
                        text_fields(parser.read_text_record_into(&mut text), &text)
                    }),
                    expected,
                    "text capacity={capacity} {context}"
                );
            }
            assert_eq!(
                push_direct_events(&chunks, format, DirectMode::Bytes),
                expected,
                "push owned {context}"
            );
            assert_eq!(
                push_direct_events(&chunks, format, DirectMode::Text),
                expected,
                "push text {context}"
            );
        }
    }
}

/// Documents whose record terminator is escaped somewhere, so a read that
/// ends right after it must not settle the record.
fn escaped_terminator_corpus() -> Vec<&'static [u8]> {
    vec![
        b"a\\\nb\n",
        b"a\\\n",
        b"\\\n\n",
        b"a\\\\\nb\n",
        b"a\\\\\\\nb\n",
        b"a,b\\\n,c\nd\n",
        b"a\\\r\nb\r\n",
        b"a\\,b\\\n\n",
        b"\"a\\\"\nb\"\n",
    ]
}

#[test]
fn escaped_terminator_at_every_read_boundary_matches_slice() {
    let formats = [
        FormatOptions::MYSQL,
        FormatOptions::MYSQL.delimiter(b',').syntax(Syntax::Strict),
        FormatOptions::PYTHON_ESCAPED,
        FormatOptions::PYTHON_ESCAPED.record_ending(RecordEnding::CrLf),
        FormatOptions::BACKSLASH_CSV,
    ];
    for &input in &escaped_terminator_corpus() {
        for format in formats {
            assert_reads_match_slice(input, format);
        }
    }
}

#[cfg(feature = "multibyte")]
#[test]
fn escaped_multibyte_terminator_at_every_read_boundary_matches_slice() {
    let formats = [
        FormatOptions::MYSQL.record_ending_sequence(b"#\n"),
        FormatOptions::PYTHON_ESCAPED.record_ending_sequence(b"#\n"),
    ];
    let corpus: [&[u8]; 4] = [b"a\\#\nb#\n", b"a#\\\nb#\n", b"a\\\\#\nb#\n", b"x\\#\n#\n"];
    for input in corpus {
        for format in formats {
            assert_reads_match_slice(input, format);
        }
    }
}

#[test]
fn every_read_route_at_every_read_boundary_matches_slice() {
    for &input in &corpus() {
        for format in formats() {
            assert_reads_match_slice(input, format);
        }
    }
}
