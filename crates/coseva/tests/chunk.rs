// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the borrowing chunk interface of the push parser.

use std::io::{self, Read, Write};
use std::num::NonZeroUsize;
use std::ops::Range;

#[cfg(feature = "multibyte")]
use coseva::TextRecord;
use coseva::config::{FieldCount, FormatOptions, Headers, Limits, ParseOptions, ReadBom, Recovery, Syntax};
use coseva::format::{Csv, CsvFormat};
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, Error, ErrorKind, Location, Predicate};

/// One record as the tests compare them: fields, NULL flags, extent, and index.
#[derive(Debug, PartialEq, Eq)]
struct Shape {
    fields: Vec<Vec<u8>>,
    nulls: Vec<bool>,
    byte_range: Range<usize>,
    index: u64,
}

fn shape(record: &ByteRecord) -> Shape {
    let nulls = (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect();
    Shape {
        fields: record.iter().map(<[u8]>::to_vec).collect(),
        nulls,
        byte_range: record.byte_range(),
        index: record.index(),
    }
}

fn nonzero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("chunk size must be nonzero")
}

/// Read `input` through `ByteReader`, cut into chunks of `size` bytes, and
/// return the shapes plus the reset reader for reuse tests.
fn chunked_with_reset<F: CsvFormat>(parser: ByteReader<F>, input: &[u8], size: NonZeroUsize) -> Result<(Vec<Shape>, ByteReader<F>), Error> {
    let mut shapes = Vec::new();
    let reset = collect_chunks(parser, input, size, &mut shapes)?;
    Ok((shapes, reset))
}

fn collect_chunks<F: CsvFormat>(
    mut parser: ByteReader<F>,
    input: &[u8],
    size: NonZeroUsize,
    shapes: &mut Vec<Shape>,
) -> Result<ByteReader<F>, Error> {
    let mut record = ByteRecord::new();
    for piece in input.chunks(size.get()) {
        let mut items = parser.push(piece)?;
        while let Some(mut line) = items.next_line()? {
            line.read_byte_record_into(&mut record)?;
            shapes.push(shape(&record));
        }
    }
    let mut items = parser.finish()?;
    while let Some(mut line) = items.next_line()? {
        line.read_byte_record_into(&mut record)?;
        shapes.push(shape(&record));
    }
    Ok(items.into_reset_reader().expect("the finished session was fully drained"))
}

fn chunked<F: CsvFormat>(parser: ByteReader<F>, input: &[u8], size: NonZeroUsize) -> Result<Vec<Shape>, Error> {
    chunked_with_reset(parser, input, size).map(|(shapes, _)| shapes)
}

/// The same records read from the whole input at once.
fn whole(input: &[u8], options: ParseOptions) -> Result<Vec<Shape>, Error> {
    let mut parser = SliceReader::<Csv>::new(input, options)?;
    let mut shapes = Vec::new();
    while let Some(mut line) = parser.next_line()? {
        let mut record = ByteRecord::new();
        line.read_byte_record_into(&mut record)?;
        shapes.push(shape(&record));
    }
    Ok(shapes)
}

/// The first field of the next record, if the chunk holds one.
fn first_field<B: AsRef<[u8]>, F: CsvFormat>(chunk: &mut ReaderItems<'_, B, F>) -> Option<Vec<u8>> {
    let mut line = chunk.next_line().expect("records parse")?;
    let record = line.record().expect("record parses");
    Some(record.get(0).unwrap_or_default().to_vec())
}

fn unheaded() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn fields(shapes: &[Shape]) -> Vec<Vec<Vec<u8>>> {
    shapes.iter().map(|shape| shape.fields.clone()).collect()
}

#[test]
fn default_reader_consumes_headers_across_chunked_documents_and_reset() {
    let input = b"x,y\nalpha,\"two\nlines\"\nbeta,last\n";
    let (shapes, parser) = chunked_with_reset(ByteReader::default(), input, nonzero(3)).expect("first chunked parse");
    assert_eq!(
        fields(&shapes),
        [
            vec![b"alpha".to_vec(), b"two\nlines".to_vec()],
            vec![b"beta".to_vec(), b"last".to_vec()]
        ]
    );
    assert_eq!(shapes.iter().map(|shape| shape.index).collect::<Vec<_>>(), [1, 2]);

    let (shapes, _) = chunked_with_reset(parser, b"first,second\nnew,values\n", nonzero(5)).expect("second chunked parse");
    assert_eq!(fields(&shapes), [vec![b"new".to_vec(), b"values".to_vec()]]);
    assert_eq!(shapes[0].index, 1);
}

#[test]
fn records_aligned_with_chunk_boundaries_are_all_reported() {
    let input = b"a,1\nb,2\nc,3\n";
    let parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
    let shapes = chunked(parser, input, nonzero(4)).expect("records parse");
    assert_eq!(
        fields(&shapes),
        vec![
            vec![b"a".to_vec(), b"1".to_vec()],
            vec![b"b".to_vec(), b"2".to_vec()],
            vec![b"c".to_vec(), b"3".to_vec()],
        ]
    );
}

#[test]
fn a_record_split_across_two_chunks_is_reassembled() {
    let input = b"alpha,beta\ngamma,delta\n";
    let mut parser = ByteReader::<Csv>::new(unheaded()).expect("parser");

    let mut shapes = Vec::new();
    {
        let mut items = parser.push(&input[..14]).expect("push");
        while let Some(mut line) = items.next_line().expect("records parse") {
            shapes.push(line.record().expect("record parses").get(0).map(<[u8]>::to_vec));
        }
    }
    assert_eq!(shapes, vec![Some(b"alpha".to_vec())]);

    {
        let mut items = parser.push(&input[14..]).expect("push");
        while let Some(mut line) = items.next_line().expect("records parse") {
            shapes.push(line.record().expect("record parses").get(0).map(<[u8]>::to_vec));
        }
    }
    let mut items = parser.finish().expect("finish");
    assert!(items.next_line().expect("eof").is_none());
    assert_eq!(shapes, vec![Some(b"alpha".to_vec()), Some(b"gamma".to_vec())]);
}

#[test]
fn a_record_split_across_three_chunks_keeps_its_extent() {
    let input = b"one,two,three\nfour,five,six\n";
    let expected = whole(input, unheaded()).expect("records parse");

    // Cut the second record twice, so its middle chunk completes nothing.
    let mut parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
    let mut shapes = Vec::new();
    for bounds in [0..17, 17..21, 21..input.len()] {
        let mut items = parser.push(&input[bounds]).expect("push");
        while let Some(mut line) = items.next_line().expect("records parse") {
            let mut record = ByteRecord::new();
            line.read_byte_record_into(&mut record).expect("record");
            shapes.push(shape(&record));
        }
    }
    let mut items = parser.finish().expect("finish");
    while let Some(mut line) = items.next_line().expect("records parse") {
        let mut record = ByteRecord::new();
        line.read_byte_record_into(&mut record).expect("record");
        shapes.push(shape(&record));
    }
    assert_eq!(shapes, expected);
}

#[test]
fn a_quoted_record_ending_split_across_chunks_stays_one_field() {
    let input = b"\"a\nb\",second\nthird,fourth\n";
    let expected = whole(input, unheaded()).expect("records parse");
    for size in 1..=input.len() {
        let parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
        let shapes = chunked(parser, input, nonzero(size)).expect("records parse");
        assert_eq!(shapes, expected, "chunk size {size}");
    }
}

#[test]
fn a_chunk_holding_no_whole_record_reports_nothing() {
    let input = b"city,pop\n";
    let mut parser = ByteReader::with_options(FormatOptions::CSV, unheaded()).expect("valid options");
    {
        let mut items = parser.push(&input[..5]).expect("push");
        assert!(items.next_line().expect("no record").is_none());
    }

    {
        let mut items = parser.push(&input[5..]).expect("push");
        assert_eq!(first_field(&mut items).as_deref(), Some(&b"city"[..]));
        assert!(items.next_line().expect("no record").is_none());
    }
    let mut items = parser.finish().expect("finish");
    assert!(items.next_line().expect("no record").is_none());
}

#[test]
fn empty_chunks_are_accepted_and_change_nothing() {
    let mut parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
    for _ in 0..3 {
        let mut items = parser.push(&b""[..]).expect("push");
        assert!(items.next_line().expect("no record").is_none());
    }

    let mut seen = Vec::new();
    {
        let mut items = parser.push(&b"a,b\nc,"[..]).expect("push");
        while let Some(mut line) = items.next_line().expect("records parse") {
            seen.push(line.record().expect("record").get(0).map(<[u8]>::to_vec));
        }
    }
    assert_eq!(seen, vec![Some(b"a".to_vec())]);

    // An empty chunk before the stream ends still reports nothing, and
    // `finish` releases the unterminated tail.
    {
        let mut items = parser.push(&b""[..]).expect("push");
        assert!(items.next_line().expect("no record").is_none());
    }

    let mut items = parser.finish().expect("finish");
    assert_eq!(first_field(&mut items).as_deref(), Some(&b"c"[..]));
    assert!(items.next_line().expect("eof").is_none());
}

#[test]
fn a_byte_order_mark_split_across_chunks_is_stripped() {
    let input = b"\xEF\xBB\xBFa,b\nc,d\n";
    let expected = whole(input, unheaded()).expect("records parse");
    assert_eq!(
        fields(&expected),
        vec![vec![b"a".to_vec(), b"b".to_vec()], vec![b"c".to_vec(), b"d".to_vec()],]
    );
    for size in 1..=input.len() {
        let parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
        let shapes = chunked(parser, input, nonzero(size)).expect("records parse");
        assert_eq!(shapes, expected, "chunk size {size}");
    }
}

#[test]
fn a_rejected_byte_order_mark_split_across_chunks_still_fails() {
    let input = b"\xEF\xBB\xBFa,b\n";
    for size in 1..=input.len() {
        let format = FormatOptions::CSV.read_bom(ReadBom::Reject);
        let parser = ByteReader::with_options(format, unheaded()).expect("valid options");
        let error = chunked(parser, input, nonzero(size)).expect_err("the mark is rejected");
        assert_eq!(error.kind(), ErrorKind::RejectedBom, "chunk size {size}");
    }
}

#[test]
fn headers_arriving_in_the_first_chunk_are_available_afterwards() {
    let mut parser = ByteReader::<Csv>::new(ParseOptions::new()).expect("parser");
    {
        let mut items = parser.push(&b"city,pop\nBoston,650706\nLondon,1\n"[..]).expect("push");
        assert_eq!(first_field(&mut items).as_deref(), Some(&b"Boston"[..]));
        assert_eq!(first_field(&mut items).as_deref(), Some(&b"London"[..]));
        assert!(items.next_line().expect("eof").is_none());
    }

    assert!(parser.has_headers());
    assert_eq!(parser.header_index("pop"), Some(1));
    assert_eq!(
        parser.headers().map(ByteRecord::len),
        Some(2),
        "the header record survives the chunk it arrived in"
    );
}

#[test]
fn headers_split_across_chunks_are_still_discovered() {
    let mut parser = ByteReader::<Csv>::new(ParseOptions::new()).expect("parser");
    let mut shapes = Vec::new();
    let mut record = ByteRecord::new();
    for piece in b"city,pop\nBoston,650706\n".chunks(3) {
        let mut items = parser.push(piece).expect("push");
        while let Some(mut line) = items.next_line().expect("records parse") {
            line.read_byte_record_into(&mut record).expect("record");
            shapes.push(shape(&record));
        }
    }
    assert_eq!(fields(&shapes), vec![vec![b"Boston".to_vec(), b"650706".to_vec()]]);
    assert_eq!(parser.header_index("city"), Some(0));
}

#[test]
fn every_chunk_size_agrees_with_the_slice_parser() {
    let input: &[u8] = b"city,pop,note\r\n\
Boston,650706,ok\r\n\
London,8982000,\"quoted, with \"\"escapes\"\"\nand a newline\"\r\n\
Paris,2148000,\r\n\
,,\r\n\
Tokyo,13960000,last";
    let expected = whole(input, ParseOptions::new()).expect("records parse");
    assert_eq!(expected.len(), 5);
    for size in 1..=input.len().saturating_add(4) {
        let parser = ByteReader::<Csv>::new(ParseOptions::new()).expect("parser");
        let shapes = chunked(parser, input, nonzero(size)).expect("records parse");
        assert_eq!(shapes, expected, "chunk size {size}");
    }
}

#[test]
fn dropping_reader_items_early_cancels_the_reader() {
    let mut parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
    {
        let mut items = parser.push(&b"a,1\nb,2\n"[..]).expect("push");
        let mut line = items.next_line().expect("record").expect("one record");
        assert_eq!(line.record().expect("record").get(0), Some(&b"a"[..]));
        // Dropping before draining to `None` cancels the reader.
    }
    let err = parser.push(&b"c,3\n"[..]).expect_err("early drop cancels stream");
    assert_eq!(err.kind(), ErrorKind::Cancelled);
}

#[test]
fn a_record_beyond_the_limit_is_reported_once_it_cannot_grow() {
    let limits = Limits::new(8, 64, 8);
    let mut parser = ByteReader::<Csv>::new(unheaded().limits(limits)).expect("parser");
    let input = vec![b'x'; 1024];
    let error = {
        let mut items = parser.push(input.as_slice()).expect("push");
        items.next_line().expect_err("the limit has to be reported")
    };
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 8 });
    assert_eq!(error.location().byte, 9);
}

#[test]
fn pushing_a_large_chunk_stays_within_the_record_limit() {
    let limits = Limits::new(64, 64, 64);
    let mut parser = ByteReader::<Csv>::new(unheaded().limits(limits)).expect("parser");
    let mut input = Vec::new();
    let rows = if cfg!(miri) { 33 } else { 4096 };
    for index in 0..rows {
        writeln!(input, "{index},value").expect("write to Vec cannot fail");
    }

    let mut count = 0_usize;
    {
        let mut items = parser.push(input.as_slice()).expect("push");
        while items.next_line().expect("record").is_some() {
            count += 1;
        }
    }
    let mut items = parser.finish().expect("finish");
    assert!(items.next_line().expect("eof").is_none());
    assert_eq!(count, rows);
}

#[test]
fn filtering_over_chunks_matches_filtering_over_the_whole_input() {
    let input = b"city,pop\nBoston,650706\nLondon,8982000\nBoston,1\n";
    let predicate = Predicate::equals("city", "Boston");
    for size in 1..=input.len() {
        let mut parser = ByteReader::<Csv>::new(ParseOptions::new()).expect("parser");
        let mut matched = Vec::new();
        for piece in input.chunks(size) {
            let mut items = parser.push(piece).expect("push");
            while let Some(mut line) = items.next_matching_line(&predicate).expect("records parse") {
                matched.push(line.record().expect("record").get(1).map(<[u8]>::to_vec));
            }
        }
        let mut items = parser.finish().expect("finish");
        while let Some(mut line) = items.next_matching_line(&predicate).expect("records parse") {
            matched.push(line.record().expect("record").get(1).map(<[u8]>::to_vec));
        }
        assert_eq!(matched, vec![Some(b"650706".to_vec()), Some(b"1".to_vec())], "chunk size {size}");
    }
}

/// A first chunk that is exactly the header record, with nothing of the
/// first data record following it, exercises the borrowed literal skip
/// before headers are known: the skip must not mistake the still-unconsumed
/// header for a rejected data record and search past it, or header discovery
/// never runs and every predicate lookup on a named column fails.
#[test]
fn a_first_chunk_that_is_exactly_the_header_does_not_let_the_literal_skip_run_early() {
    let header = b"city,pop\n";
    let rest = b"Boston,650706\nLondon,8982000\n";
    let predicate = Predicate::equals("city", "Boston");
    let mut parser = ByteReader::<Csv>::new(ParseOptions::new()).expect("parser");

    {
        let mut items = parser.push(&header[..]).expect("push");
        assert!(
            items.next_matching_line(&predicate).expect("records parse").is_none(),
            "the header alone completes no data record"
        );
    }

    {
        let mut items = parser.push(&rest[..]).expect("push");
        let mut line = items
            .next_matching_line(&predicate)
            .expect("records parse")
            .expect("Boston still matches");
        assert_eq!(line.record().expect("record").get(1), Some(&b"650706"[..]));
        assert!(
            items.next_matching_line(&predicate).expect("records parse").is_none(),
            "London does not match"
        );
    }
    let mut items = parser.finish().expect("finish");
    assert!(items.next_matching_line(&predicate).expect("eof").is_none());
}

#[test]
fn a_parser_reused_after_reset_reads_chunks_from_the_start() {
    let parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
    let (first, parser) = chunked_with_reset(parser, b"a,1\nb,2\n", nonzero(3)).expect("records parse");
    let second = chunked(parser, b"a,1\nb,2\n", nonzero(5)).expect("records parse");
    assert_eq!(first, second);
}

#[test]
fn the_reported_location_tracks_the_stream_across_chunks() {
    let input = b"a,1\nb,2\nc,3\n";
    let mut parser = ByteReader::<Csv>::new(unheaded()).expect("parser");
    assert_eq!(parser.location().byte, 0);

    // Two whole records and the start of a third.
    {
        let mut items = parser.push(&input[..10]).expect("push");
        while items.next_line().expect("records parse").is_some() {}
    }
    let at = parser.location();
    assert_eq!(at.byte, 8, "the parser stands at the start of the tail");
    assert_eq!(at.line, 3);
    assert_eq!(at.record, 2);

    {
        let mut items = parser.push(&input[10..]).expect("push");
        assert_eq!(first_field(&mut items).as_deref(), Some(&b"c"[..]));
        assert!(items.next_line().expect("eof").is_none());
    }
    assert_eq!(parser.location().byte, input.len());
    let mut items = parser.finish().expect("finish");
    assert!(items.next_line().expect("eof").is_none());
}

/// Keep the ordered prefix even when the parser eventually fails.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    rows: Vec<Shape>,
    error: Option<(ErrorKind, Location, Option<String>)>,
}

fn observe(read: impl FnOnce(&mut Vec<Shape>) -> Result<(), Error>) -> Outcome {
    let mut rows = Vec::new();
    let error = read(&mut rows)
        .err()
        .map(|error| (error.kind(), error.location(), error.field_name().map(str::to_owned)));
    Outcome { rows, error }
}

/// The whole input read at once through the dynamic slice parser, the oracle.
fn whole_dyn(input: &[u8], format: FormatOptions, options: ParseOptions) -> Outcome {
    observe(|shapes| {
        let mut parser = SliceReader::with_options(input, format, options)?;
        while let Some(mut line) = parser.next_line()? {
            let mut record = ByteRecord::new();
            line.read_byte_record_into(&mut record)?;
            shapes.push(shape(&record));
        }
        Ok(())
    })
}

/// The same input pushed through the dynamic chunk interface in `size`-byte
/// pieces.
fn chunked_dyn(input: &[u8], size: NonZeroUsize, format: FormatOptions, options: ParseOptions) -> Outcome {
    observe(|shapes| {
        let parser = ByteReader::with_options(format, options)?;
        collect_chunks(parser, input, size, shapes)?;
        Ok(())
    })
}

/// A reader that hands out at most `size` bytes per `read` call, so the
/// `IoReader`'s refills land on the same boundaries the push arm cuts on.
struct ChunkReader<'a> {
    input: &'a [u8],
    size: NonZeroUsize,
}

impl Read for ChunkReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let taken = self.size.get().min(buf.len()).min(self.input.len());
        buf[..taken].copy_from_slice(&self.input[..taken]);
        self.input = &self.input[taken..];
        Ok(taken)
    }
}

/// The same input pulled through the streaming front end, refilled `size`
/// bytes at a time.
fn streamed_dyn(input: &[u8], size: NonZeroUsize, format: FormatOptions, options: ParseOptions) -> Outcome {
    observe(|shapes| {
        let reader = ChunkReader { input, size };
        let mut parser = IoReader::with_options(reader, format, options)?;
        let mut record = ByteRecord::new();
        while let Some(mut line) = parser.next_line()? {
            line.read_byte_record_into(&mut record)?;
            shapes.push(shape(&record));
        }
        Ok(())
    })
}

/// Assert that every chunk boundary reproduces the oracle for one input,
/// through both incremental front ends.
///
/// The push arm and the `io` arm cut the input identically, so a divergence
/// that only one of them has is a divergence in that front end rather than in
/// the boundary pre-scan they share.
fn assert_every_boundary_matches(input: &[u8], format: FormatOptions, options: &ParseOptions) -> Outcome {
    let expected = whole_dyn(input, format, options.clone());
    for size in 1..=input.len().max(1) {
        let size = nonzero(size);
        let actual = chunked_dyn(input, size, format, options.clone());
        assert_eq!(
            actual,
            expected,
            "chunk size {size} diverged for input {:?} ({format:?})",
            String::from_utf8_lossy(input),
        );

        let streamed = streamed_dyn(input, size, format, options.clone());
        assert_eq!(
            streamed,
            expected,
            "io read size {size} diverged for input {:?} ({format:?})",
            String::from_utf8_lossy(input),
        );
    }
    expected
}

/// Run the whole corpus through one format at every boundary.
fn sweep(format: FormatOptions, options: &ParseOptions, corpus: &[&[u8]]) {
    for input in corpus {
        assert_every_boundary_matches(input, format, options);
    }
}

/// Adversarial CSV inputs that exercise the resume state machine and the paths
/// that decline it: embedded terminators and delimiters inside quotes, doubled
/// quotes, empty quoted fields, stray bytes after a close quote, quotes away
/// from a field start, CRLF, multibyte data, and unterminated tails.
const CSV_CORPUS: &[&[u8]] = &[
    b"a,b,c\n",
    b"alpha,beta,gamma\ndelta,epsilon,zeta\n",
    b"\"a\nb\",second\nthird,fourth\n",
    b"\"a,b\",c\n",
    b"\"a\"\"b\",c\n",
    b"\"\",\"\"\n",
    b"\"multi\r\nline\",x\ny,z\n",
    b"one,\"two\",three\nfour,\"five\",six\n",
    b"\"lead\",plain\nplain,\"trail\"\n",
    b"a,b\r\nc,d\r\n",
    b"trailing,no,newline",
    b"\"unterminated,quote\n",
    b"a,\"b\"x,c\n",
    b"x\"y,z\n",
    b"a,b,c\n\nd,e,f\n",
    b"\xE2\x9C\x93,check\ndata,\xE2\x82\xAC\n",
    b",,,\n",
    b"\\N,,\"\",a\n",
    b"\"\"\"\",x\n",
    b"\"long quoted field that spans more than one structural block of input\",tail\n",
    b"first\n\"second\nwith\nmany\nlines\"\nthird\n",
];

/// Inputs for a dialect whose delimiter and record ending are two bytes each.
///
/// The interesting cases are the ones with a *lone* lead byte — a `|` that no
/// second `|` follows, an `@` that no second `@` follows — and sequences that a
/// chunk boundary can fall inside. Those are what the pre-scan's three
/// tail-confirmation guards exist for: a window that ends mid-sequence has to
/// decline to decide rather than guess.
#[cfg(feature = "multibyte")]
const MULTIBYTE_CORPUS: &[&[u8]] = &[
    b"a||b||c@@",
    b"alpha||beta@@gamma||delta@@",
    b"\"a@@b\"||second@@third||fourth@@",
    b"\"a||b\"||c@@",
    b"a|b||c@@",
    b"a@b||c@@",
    b"\"quoted|\"||x@@",
    b"\"quoted@\"||x@@",
    b"trailing||no||ending",
    b"\"unterminated||quote@@",
    b"a||\"b\"x||c@@",
    b"x\"y||z@@",
    b"||||@@",
    b"\"\"||\"\"@@",
    b"a||b@@@@c||d@@",
    b"ends with a delimiter lead|@@",
    b"ends with an ending lead@",
    b"a||b@",
    b"a||b|",
    b"\"long quoted field spanning more than one structural block\"||tail@@",
];

#[cfg(feature = "multibyte")]
#[test]
fn resume_reproduces_the_oracle_for_multibyte_delimiters_and_endings() {
    // A chunk cut inside a multi-byte delimiter or record ending exercises the
    // pre-scan's tail guards, which must defer until the full separator arrives.
    let multibyte = FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"@@");
    sweep(multibyte, &unheaded(), MULTIBYTE_CORPUS);

    // One axis at a time, so a guard that only the delimiter path or only the
    // ending path reaches is still exercised on its own.
    let multibyte_delimiter = FormatOptions::CSV.delimiter_sequence(b"||");
    let single_ending: Vec<Vec<u8>> = MULTIBYTE_CORPUS
        .iter()
        .map(|input| String::from_utf8_lossy(input).replace("@@", "\n").into_bytes())
        .collect();
    for input in &single_ending {
        assert_every_boundary_matches(input, multibyte_delimiter, &unheaded());
    }

    let multibyte_ending = FormatOptions::CSV.record_ending_sequence(b"@@");
    let single_delimiter: Vec<Vec<u8>> = MULTIBYTE_CORPUS
        .iter()
        .map(|input| String::from_utf8_lossy(input).replace("||", ",").into_bytes())
        .collect();
    for input in &single_delimiter {
        assert_every_boundary_matches(input, multibyte_ending, &unheaded());
    }

    // Separators of three or more bytes can have chunk boundaries land inside
    // their tails. The appended non-token candidates share the lead byte and
    // initial tail bytes with `<->` and `[==]` while differing at a later tail
    // byte, distinguishing complete-tail comparison from prefix-only checks.
    let wide = FormatOptions::CSV.delimiter_sequence(b"<->").record_ending_sequence(b"[==]");
    let mut wide_corpus: Vec<Vec<u8>> = MULTIBYTE_CORPUS
        .iter()
        .map(|input| {
            String::from_utf8_lossy(input)
                .replace("||", "<->")
                .replace("@@", "[==]")
                .into_bytes()
        })
        .collect();
    wide_corpus.push(b"a<-xb<->c[=x]d[==]e[==x]f<->g[==]".to_vec());
    for input in &wide_corpus {
        assert_every_boundary_matches(input, wide, &unheaded());
    }

    let malformed = b"a<->b[==]c<->d[==]\"unfinished";
    let outcome = assert_every_boundary_matches(malformed, wide, &unheaded());
    assert_eq!(
        fields(&outcome.rows),
        [vec![b"a".to_vec(), b"b".to_vec()], vec![b"c".to_vec(), b"d".to_vec()]]
    );
    assert_eq!(outcome.error.unwrap().0, ErrorKind::UnterminatedQuotedField);
}

#[cfg(feature = "multibyte")]
#[test]
fn delimiter_prefix_does_not_expose_an_embedded_terminator() {
    let format = FormatOptions::CSV.delimiter_sequence(b"|;|").record_ending_sequence(b";");
    let outcome = assert_every_boundary_matches(b"a|;|b;", format, &unheaded());
    assert!(outcome.error.is_none());
    assert_eq!(fields(&outcome.rows), [vec![b"a".to_vec(), b"b".to_vec()]]);
    assert_eq!(outcome.rows[0].byte_range, 0..6);
    sweep(format, &unheaded(), &[b"a|;xb;", b"a|;", b"a|", b"\"a\"|;|b;"]);
    assert_every_boundary_matches(b"a|;|b;c|;|d;", format, &ParseOptions::new());

    let spaced = format.delimiter_sequence(b" ;|").syntax(Syntax::Compatible(Recovery::PERMISSIVE));
    assert_every_boundary_matches(b"\"a\" ;|b;", spaced, &unheaded());
}

#[cfg(feature = "multibyte")]
fn assert_text_boundaries(input: &[u8], format: FormatOptions) -> Outcome {
    let expected = observe(|rows| {
        let mut parser = SliceReader::with_options(input, format, unheaded())?;
        let mut text = TextRecord::new();
        while let Some(mut line) = parser.next_line()? {
            line.read_text_record_into(&mut text)?;
            rows.push(shape(&text.to_byte_record()));
        }
        Ok(())
    });
    for size in 1..=input.len() {
        let pushed = observe(|rows| {
            let mut parser = ByteReader::with_options(format, unheaded())?;
            let mut text = TextRecord::new();
            for piece in input.chunks(size) {
                let mut items = parser.push(piece)?;
                while items.read_text_record_into(&mut text)? {
                    rows.push(shape(&text.to_byte_record()));
                }
            }
            let mut items = parser.finish()?;
            while items.read_text_record_into(&mut text)? {
                rows.push(shape(&text.to_byte_record()));
            }
            Ok(())
        });
        assert_eq!(pushed, expected, "chunk size {size} for {input:?}");
        let streamed = observe(|rows| {
            let size = nonzero(size);
            let mut parser = IoReader::with_options(ChunkReader { input, size }, format, unheaded())?;
            let mut text = TextRecord::new();
            while parser.read_text_record_into(&mut text)? {
                rows.push(shape(&text.to_byte_record()));
            }
            Ok(())
        });
        assert_eq!(streamed, expected, "read size {size} for {input:?}");
    }
    expected
}

#[cfg(feature = "multibyte")]
#[test]
fn direct_text_reads_exclude_only_confirmed_separators_from_utf8_validation() {
    let delimiter = FormatOptions::CSV.delimiter_sequence(b"\xff|");
    let ending = FormatOptions::CSV.record_ending_sequence(b"\xff|");
    for (format, input) in [(delimiter, &b"a\xff|b\n"[..]), (ending, b"a,b\xff|")] {
        let bytes = assert_every_boundary_matches(input, format, &unheaded());
        assert_eq!(fields(&bytes.rows), [vec![b"a".to_vec(), b"b".to_vec()]]);
        assert_eq!(assert_text_boundaries(input, format), bytes);
        for invalid in [&b"a\xffx\n"[..], b"a\xff"] {
            let outcome = assert_text_boundaries(invalid, format);
            assert!(matches!(outcome.error, Some((ErrorKind::InvalidUtf8(_), _, _))));
        }
    }
}

#[test]
fn resume_reproduces_the_oracle_for_default_csv_at_every_boundary() {
    sweep(FormatOptions::CSV, &unheaded(), CSV_CORPUS);
}

#[test]
fn resume_reproduces_the_oracle_with_discovered_headers() {
    sweep(FormatOptions::CSV, &ParseOptions::new(), CSV_CORPUS);
}

#[test]
fn resume_reproduces_the_oracle_for_tab_and_semicolon_and_pipe() {
    // Eligible non-comma dialects: the delimiter changes but the resume rules
    // are the same. Re-spell the comma corpus into each.
    for (format, delimiter) in [
        (FormatOptions::TSV, b'\t'),
        (FormatOptions::SEMICOLON, b';'),
        (FormatOptions::PIPE, b'|'),
    ] {
        let corpus: Vec<Vec<u8>> = CSV_CORPUS
            .iter()
            .map(|input| input.iter().map(|&byte| if byte == b',' { delimiter } else { byte }).collect())
            .collect();
        for input in &corpus {
            assert_every_boundary_matches(input, format, &unheaded());
        }
    }
}

#[test]
fn resume_reproduces_the_oracle_across_dialects() {
    // Compare both resumable dialects (backslash, MySQL, unquoted escapes,
    // CRLF endings, skip-initial-space, Postgres NULLs) and full-reparse
    // fallbacks (comments and blank-record skipping) against the slice parser
    // at every boundary.
    for format in [
        FormatOptions::BACKSLASH_CSV,
        FormatOptions::MYSQL,
        FormatOptions::RFC4180,
        FormatOptions::COMMENTED_CSV,
        FormatOptions::PYTHON_CSV,
        FormatOptions::PYTHON_ESCAPED,
        FormatOptions::POSTGRES_COPY_CSV,
    ] {
        sweep(format, &unheaded(), CSV_CORPUS);
    }
}

#[test]
fn resume_reproduces_the_oracle_under_tight_limits() {
    // A record or field that overruns its limit must report the same error at
    // the same byte no matter how the window grew to reveal it.
    let options = unheaded().limits(Limits::new(12, 6, 4));
    sweep(FormatOptions::CSV, &options, CSV_CORPUS);
}

#[test]
fn resume_reproduces_the_oracle_under_a_fixed_field_count() {
    let options = unheaded().field_count(FieldCount::Exact(3));
    sweep(FormatOptions::CSV, &options, CSV_CORPUS);
}

#[test]
fn resume_reproduces_the_oracle_with_compatible_recovery() {
    // Sweep parser parity in compatible mode with recovery disabled.
    let format = FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::NONE));
    sweep(format, &unheaded(), CSV_CORPUS);
}

#[test]
fn resume_keeps_a_long_record_delivered_one_byte_at_a_time_correct() {
    // A single record whose quoted field is far larger than any window forces
    // the resume path to carry its checkpoint across thousands of one-byte
    // growths. Quadratic re-parsing would make this unbearably slow; a linear
    // resume returns immediately. Correctness is asserted against the oracle.
    let mut input = Vec::new();
    input.extend_from_slice(b"\"");
    for index in 0..if cfg!(miri) { 257_u32 } else { 20_000 } {
        // Embed terminators, delimiters, and doubled quotes inside the quotes
        // so the scan must track quoting across the whole field.
        match index % 7 {
            0 => input.extend_from_slice(b"\n"),
            1 => input.extend_from_slice(b","),
            2 => input.extend_from_slice(b"\"\""),
            _ => input.push(b'a' + u8::try_from(index % 26).expect("fits")),
        }
    }
    input.extend_from_slice(b"\",tail\nnext,row\n");

    let expected = whole_dyn(&input, FormatOptions::CSV, unheaded());
    for size in [1_usize, 2, 3, 7, 32, 64, 4096] {
        let actual = chunked_dyn(&input, nonzero(size), FormatOptions::CSV, unheaded());
        assert_eq!(actual, expected, "chunk size {size}");
    }
    assert!(expected.error.is_none());
    assert_eq!(expected.rows.len(), 2);
}

/// Push one long adversarial record for `format` through the chunk interface at
/// several chunk sizes and assert every one reproduces the oracle. One field
/// far larger than any window carries that dialect's structural bytes, so the
/// resume checkpoint must survive across the growths. Quadratic re-parsing
/// would make the one-byte case crawl; the `shapes.len() >= 2` check keeps a
/// corpus that stops before the long field ends from passing by accident.
fn assert_long_record_chunks(format: FormatOptions, input: &[u8]) {
    let expected = whole_dyn(input, format, unheaded());
    for size in [1_usize, 32, 4096] {
        let actual = chunked_dyn(input, nonzero(size), format, unheaded());
        assert_eq!(actual, expected, "format={format:?} chunk size {size}");
    }
    assert!(
        expected.error.is_none() && expected.rows.len() >= 2,
        "format={format:?} corpus must parse as a long record plus a tail",
    );
}

#[test]
fn resume_keeps_long_records_of_every_resuming_dialect_correct() {
    // The push short-circuit and engine resume path must keep long records
    // linear and correct across every resumable dialect family. Each corpus
    // buries the dialect's structural bytes inside one field so the scan
    // tracks quoting and escape state across chunk growths.
    let reps = if cfg!(miri) { 257_u32 } else { 8_000 };
    let letter = |index: u32| b'a' + u8::try_from(index % 26).expect("fits");

    // CRLF endings, doubled-quote escapes.
    let mut crlf = vec![b'"'];
    for index in 0..reps {
        match index % 7 {
            0 => crlf.extend_from_slice(b"\r\n"),
            1 => crlf.push(b','),
            2 => crlf.extend_from_slice(b"\"\""),
            _ => crlf.push(letter(index)),
        }
    }
    crlf.extend_from_slice(b"\",tail\r\nnext,row\r\n");
    assert_long_record_chunks(FormatOptions::RFC4180, &crlf);

    // Backslash escapes inside a quoted field.
    let mut backslash = vec![b'"'];
    for index in 0..reps {
        match index % 7 {
            0 => backslash.extend_from_slice(b"\\\""),
            1 => backslash.extend_from_slice(b"\\\\"),
            2 => backslash.push(b','),
            3 => backslash.push(b'\n'),
            _ => backslash.push(letter(index)),
        }
    }
    backslash.extend_from_slice(b"\",tail\nnext,row\n");
    assert_long_record_chunks(FormatOptions::BACKSLASH_CSV, &backslash);

    // MySQL: unquoted, tab-delimited, backslash-escaped structural bytes.
    let mut mysql = Vec::new();
    for index in 0..reps {
        match index % 7 {
            0 => mysql.extend_from_slice(b"\\\t"),
            1 => mysql.extend_from_slice(b"\\\n"),
            2 => mysql.extend_from_slice(b"\\\\"),
            _ => mysql.push(letter(index)),
        }
    }
    mysql.extend_from_slice(b"\ttail\nnext\trow\n");
    assert_long_record_chunks(FormatOptions::MYSQL, &mysql);

    // Python QUOTE_NONE, comma-delimited, backslash escapechar.
    let mut unquoted = Vec::new();
    for index in 0..reps {
        match index % 7 {
            0 => unquoted.extend_from_slice(b"\\,"),
            1 => unquoted.extend_from_slice(b"\\\n"),
            2 => unquoted.extend_from_slice(b"\\\\"),
            _ => unquoted.push(letter(index)),
        }
    }
    unquoted.extend_from_slice(b",tail\nnext,row\n");
    assert_long_record_chunks(FormatOptions::PYTHON_ESCAPED, &unquoted);

    // skip-initial-space: the long quoted field opens after a delimiter and
    // spaces.
    let mut trim = vec![b'a', b',', b' ', b' ', b'"'];
    for index in 0..reps {
        match index % 5 {
            0 => trim.push(b'\n'),
            1 => trim.push(b','),
            2 => trim.extend_from_slice(b"\"\""),
            _ => trim.push(letter(index)),
        }
    }
    trim.extend_from_slice(b"\"\nnext\n");
    assert_long_record_chunks(FormatOptions::PYTHON_CSV, &trim);

    // Compatible recovery: quoting with permits for unquoted quotes and
    // trailing whitespace after a close quote.
    let recovery_format = FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE));
    let mut recovery = vec![b'"'];
    for index in 0..reps {
        match index % 5 {
            0 => recovery.push(b'\n'),
            1 => recovery.push(b','),
            2 => recovery.extend_from_slice(b"\"\""),
            _ => recovery.push(letter(index)),
        }
    }
    recovery.extend_from_slice(b"\"   ,pla\"in,tail\nnext,row\n");
    assert_long_record_chunks(recovery_format, &recovery);
}
