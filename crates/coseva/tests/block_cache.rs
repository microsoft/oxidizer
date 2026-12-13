// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Streaming parser checks for structural cache invalidation across windows.

use coseva::config::{Headers, ParseOptions};
use coseva::format::{Csv, CsvFormat};
use coseva::stream::ByteReader;
use coseva::stream::adapters::SliceReader;
use coseva::{ByteRecord, Error, ErrorKind};

type Shape = (Vec<Vec<u8>>, core::ops::Range<usize>, u64);

fn shape(record: &ByteRecord) -> Shape {
    (record.iter().map(<[u8]>::to_vec).collect(), record.byte_range(), record.index())
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn slice_shapes(input: &[u8], options: ParseOptions) -> Result<Vec<Shape>, Error> {
    let mut parser = SliceReader::<Csv>::new(input, options)?;
    let mut shapes = Vec::new();
    while let Some(mut line) = parser.next_line()? {
        let mut record = ByteRecord::new();
        line.read_byte_record_into(&mut record)?;
        shapes.push(shape(&record));
    }
    Ok(shapes)
}

fn push_shapes<F: CsvFormat>(mut parser: ByteReader<F>, input: &[u8], size: usize) -> Result<Vec<Shape>, Error> {
    let mut shapes = Vec::new();
    for bytes in input.chunks(size) {
        let mut items = parser.push(bytes)?;
        while let Some(mut line) = items.next_line()? {
            let mut record = ByteRecord::new();
            line.read_byte_record_into(&mut record)?;
            shapes.push(shape(&record));
        }
    }
    let mut items = parser.finish()?;
    while let Some(mut line) = items.next_line()? {
        let mut record = ByteRecord::new();
        line.read_byte_record_into(&mut record)?;
        shapes.push(shape(&record));
    }
    Ok(shapes)
}

fn hostile_window_document(padding: usize, tail: usize) -> Vec<u8> {
    let mut input = Vec::new();
    input.extend_from_slice(b"r0,c0\n");
    input.extend_from_slice(b"r1,");
    input.extend(std::iter::repeat_n(b'a', padding));
    input.extend_from_slice(b",");
    input.extend(std::iter::repeat_n(b'b', 96));
    input.extend_from_slice(b"\n");
    input.extend_from_slice(b"r2,\"");
    input.extend(std::iter::repeat_n(b'x', 64 + tail));
    input.extend_from_slice(b",");
    input.extend(std::iter::repeat_n(b'y', 64));
    input.extend_from_slice(b"\"\n");
    input.extend_from_slice(b"r3,");
    input.extend(std::iter::repeat_n(b'z', 128 + padding));
    input.extend_from_slice(b"\n");
    input
}

fn push_parser_reassembles_records_after_structural_cache_window_shifts() -> Result<(), Error> {
    for padding in 0..64 {
        if cfg!(miri) && ![0, 1, 31, 32, 33, 63].contains(&padding) {
            continue;
        }
        for tail in [0, 1, 7, 31, 32, 33] {
            let input = hostile_window_document(padding, tail);
            let want = slice_shapes(&input, options())?;
            for size in [1, 3, 32] {
                let parser = ByteReader::<Csv>::new(options())?;
                let got = push_shapes(parser, &input, size)?;
                assert_eq!(got, want, "padding {padding}, tail {tail}, chunk size {size}");
            }

            #[cfg(feature = "test-util")]
            {
                let parser = ByteReader::<Csv>::new(options().force_general_parser(true))?;
                let got = push_shapes(parser, &input, 32)?;
                assert_eq!(got, want, "padding {padding}, tail {tail}, general");
            }
        }
    }
    Ok(())
}

#[test]
fn push_parser_reassembles_records_after_structural_cache_window_shifts_csv() -> Result<(), Error> {
    push_parser_reassembles_records_after_structural_cache_window_shifts()
}

#[test]
fn abandoning_reader_items_cancels_the_stream() -> Result<(), Error> {
    let input = b"aaaaa,bbbbb\n12,345678901234567890\nxx,yy\n";
    let mut parser = ByteReader::<Csv>::new(options())?;
    {
        let mut items = parser.push(input)?;
        let mut line = items.next_line()?.expect("first record");
        let mut record = ByteRecord::new();
        line.read_byte_record_into(&mut record)?;
        assert_eq!(record.get(0), Some(&b"aaaaa"[..]));
        // Drop `items` before exhaustion -> cancels stream.
    }
    let error = parser
        .push(b"tail\n")
        .expect_err("dropping ReaderItems before exhaustion must cancel the reader");
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    Ok(())
}
