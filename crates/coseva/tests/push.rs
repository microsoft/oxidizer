// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for the sans-I/O chunked [`ByteReader`].

use std::error::Error as StdError;

use coseva::config::{
    BlankRecords, Escape, FieldCount, FormatOptions, Headers, Limits, ParseOptions, ReadBom, RecordEnding, Recovery, Syntax,
};
use coseva::format::{Csv, CsvFormat};
use coseva::stream::adapters::SliceReader;
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, Error, ErrorKind, Predicate, TextRecord};

#[test]
fn chunks_accept_byte_containers() {
    let input = String::from("a,b\n");
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).unwrap();
    let mut items = reader.push(&input).unwrap();
    let mut line = items.next_line().unwrap().unwrap();
    assert_eq!(line.record().unwrap().get(1), Some(b"b".as_slice()));
    assert!(items.next_line().unwrap().is_none());
}

/// Push one chunk to the reader, returning every record it completed.
fn push_chunk<F: CsvFormat>(reader: &mut ByteReader<F>, chunk: &[u8]) -> Result<Vec<ByteRecord>, Error> {
    let mut records = Vec::new();
    let mut items = reader.push(chunk)?;
    drain_items(&mut items, &mut records)?;
    Ok(records)
}

/// Declare the stream complete, returning the records that releases.
fn push_finish<F: CsvFormat>(reader: ByteReader<F>) -> Result<Vec<ByteRecord>, Error> {
    let mut records = Vec::new();
    let mut items = reader.finish()?;
    drain_items(&mut items, &mut records)?;
    Ok(records)
}

/// Declare the stream complete, returning any trailing records and the reset
/// reader recovered for reuse.
fn push_finish_and_reset<F: CsvFormat>(reader: ByteReader<F>) -> Result<(Vec<ByteRecord>, ByteReader<F>), Error> {
    let mut records = Vec::new();
    let mut items = reader.finish()?;
    drain_items(&mut items, &mut records)?;
    let reset = items.into_reset_reader().expect("drained finish operation resets the reader");
    Ok((records, reset))
}

/// Collect every record the pushed chunk completes.
fn drain_items<B: AsRef<[u8]>, F: CsvFormat>(items: &mut ReaderItems<'_, B, F>, records: &mut Vec<ByteRecord>) -> Result<(), Error> {
    while let Some(mut line) = items.next_line()? {
        let mut record = ByteRecord::new();
        line.read_byte_record_into(&mut record)?;
        records.push(record);
    }
    Ok(())
}

/// Push one chunk and drain it, discarding completed records.
///
/// For tests that care about acceptance or errors rather than record contents.
fn lend<F: CsvFormat>(reader: &mut ByteReader<F>, input: &[u8]) -> Result<(), Error> {
    let mut records = Vec::new();
    let mut items = reader.push(input)?;
    drain_items(&mut items, &mut records)
}

/// Treat every record as data, bypassing the default first-record header policy.
fn unheaded_push() -> ByteReader {
    ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options")
}

#[test]
fn seeking_discards_partial_input_but_keeps_headers_and_absolute_positions() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new()
            .headers(Headers::FirstRecord)
            .field_count(FieldCount::MatchFirst),
    )
    .expect("reader");
    assert_eq!(push_chunk(&mut reader, b"name,value\nfirst,row\n").expect("first row").len(), 1);
    let boundary = reader.location();
    assert_eq!(boundary.byte, 21);
    assert_eq!(boundary.line, 3);
    assert_eq!(
        push_chunk(&mut reader, b"old,\"partial").expect("buffer tail"),
        Vec::<ByteRecord>::new()
    );
    assert_eq!(reader.seek_to(boundary).expect("seek"), boundary.byte);
    assert_eq!(reader.header_index("value"), Some(1));
    let rows = push_chunk(&mut reader, b"next,row\n").expect("row after seek");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].iter().collect::<Vec<_>>(), [b"next".as_slice(), b"row"]);
    assert_eq!(rows[0].byte_range(), 21..30);
    assert_eq!(rows[0].index(), boundary.record);
}

#[test]
fn invalid_push_seek_preserves_the_pending_record() {
    let mut reader = unheaded_push();
    assert_eq!(push_chunk(&mut reader, b"left,").expect("partial"), Vec::<ByteRecord>::new());
    let mut invalid = reader.location();
    invalid.field = 1;
    let error = reader.seek_to(invalid).expect_err("seek must start at a record boundary");
    assert_eq!(error.kind(), ErrorKind::Configuration);
    let rows = push_chunk(&mut reader, b"right\n").expect("complete original record");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].iter().collect::<Vec<_>>(), [b"left".as_slice(), b"right"]);
    assert_eq!(rows[0].byte_range(), 0..11);
}

#[test]
fn seeking_with_a_forgotten_push_operation_cancels_until_reset() {
    let mut reader = unheaded_push();
    let start = reader.location();
    std::mem::forget(reader.push(b"unread,row\n").expect("operation"));
    let error = reader.seek_to(start).expect_err("undrained operation");
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    reader.reset();
    assert_eq!(reader.seek_to(start).expect("seek after reset"), 0);
    let rows = push_chunk(&mut reader, b"fresh,row\n").expect("reader reused");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get(0), Some(b"fresh".as_slice()));
    assert_eq!(rows[0].byte_range(), 0..10);
    assert_eq!(rows[0].index(), 0);
}

#[test]
fn seeking_after_a_parse_failure_reopens_the_push_stream() {
    let mut reader = unheaded_push();
    let start = reader.location();
    assert_eq!(
        push_chunk(&mut reader, b"bad\"quote\n").expect_err("malformed field").kind(),
        ErrorKind::UnexpectedQuote,
    );
    assert_eq!(reader.seek_to(start).expect("clear latched failure"), 0);
    assert!(reader.failure().is_none());
    let rows = push_chunk(&mut reader, b"valid,row\n").expect("valid replay");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get(0), Some(b"valid".as_slice()));
    assert_eq!(rows[0].index(), 0);
}

#[test]
fn push_parser_handles_every_split_point() -> Result<(), Box<dyn StdError>> {
    let input = b"a,\"b\nc\"\nd,\"e\"\"f\"";
    for split in 0..=input.len() {
        let mut reader = unheaded_push();
        let mut records = push_chunk(&mut reader, &input[..split])?;
        records.extend(push_chunk(&mut reader, &input[split..])?);
        records.extend(push_finish(reader)?);
        assert_eq!(records.len(), 2, "split {split}");
        assert_eq!(records[0].index(), 0);
        assert_eq!(records[1].index(), 1);
        assert_eq!(records[0].get(1), Some(b"b\nc".as_slice()));
        assert_eq!(records[1].get(1), Some(b"e\"f".as_slice()));
    }
    Ok(())
}

#[test]
fn direct_owned_reads_handle_every_split_and_unterminated_tail() -> Result<(), Box<dyn StdError>> {
    let input = b"a,\"b\nc\"\nd,\"e\"\"f\"";
    for split in 0..=input.len() {
        let pieces = [&input[..split], &input[split..]];

        let mut bytes_reader = unheaded_push();
        let mut byte_record = ByteRecord::new();
        let mut byte_records = Vec::new();
        for piece in pieces {
            let mut items = bytes_reader.push(piece)?;
            while items.read_byte_record_into(&mut byte_record)? {
                byte_records.push(byte_record.clone());
            }
        }
        let mut items = bytes_reader.finish()?;
        while items.read_byte_record_into(&mut byte_record)? {
            byte_records.push(byte_record.clone());
        }

        let mut text_reader = unheaded_push();
        let mut text_record = TextRecord::new();
        let mut text_records = Vec::new();
        for piece in pieces {
            let mut items = text_reader.push(piece)?;
            while items.read_text_record_into(&mut text_record)? {
                text_records.push(text_record.clone());
            }
        }
        let mut items = text_reader.finish()?;
        while items.read_text_record_into(&mut text_record)? {
            text_records.push(text_record.clone());
        }

        assert_eq!(byte_records.len(), 2, "byte split {split}");
        assert_eq!(byte_records[0].get(1), Some(b"b\nc".as_slice()));
        assert_eq!(byte_records[1].get(1), Some(b"e\"f".as_slice()));
        assert_eq!(byte_records[0].byte_range(), 0..8);
        assert_eq!(byte_records[1].byte_range(), 8..16);
        assert_eq!(text_records.len(), 2, "text split {split}");
        assert_eq!(text_records[0].get(1), Some("b\nc"));
        assert_eq!(text_records[1].get(1), Some("e\"f"));
        assert_eq!(text_records[0].byte_range(), 0..8);
        assert_eq!(text_records[1].byte_range(), 8..16);
    }
    Ok(())
}

#[test]
fn direct_escaped_reads_handle_every_structural_split() -> Result<(), Box<dyn StdError>> {
    const ROW: &[u8] = b"\"Bo\"\"ton\",\"Ma\"\"sachusetts\",4500000,42.3601,-71.0589,true\n";
    let input = ROW.repeat(3);

    for split in 0..=input.len() {
        let mut reader = unheaded_push();
        let mut record = ByteRecord::new();
        let mut records = Vec::new();
        for piece in [&input[..split], &input[split..]] {
            let mut items = reader.push(piece)?;
            while items.read_byte_record_into(&mut record)? {
                records.push(record.clone());
            }
        }
        let mut items = reader.finish()?;
        while items.read_byte_record_into(&mut record)? {
            records.push(record.clone());
        }

        assert_eq!(records.len(), 3, "split {split}");
        for (index, record) in records.iter().enumerate() {
            assert_eq!(record.get(0), Some(&b"Bo\"ton"[..]), "split {split}");
            assert_eq!(record.get(1), Some(&b"Ma\"sachusetts"[..]), "split {split}");
            assert_eq!(record.byte_range(), index * ROW.len()..(index + 1) * ROW.len(), "split {split}");
        }
    }
    Ok(())
}

#[test]
fn named_filters_resolve_split_headers_with_bom_and_comments() -> Result<(), Box<dyn StdError>> {
    let fixtures: [(Option<u8>, &[u8]); 2] = [
        (None, b"\xEF\xBB\xBFcity,\"country\"\nBoston,US\nParis,FR"),
        (Some(b'#'), b"\xEF\xBB\xBF#before\ncity,\"country\"\n#after\nBoston,US\nParis,FR"),
    ];
    let predicate = Predicate::equals("country", "US");
    for (comment, input) in fixtures {
        for split in 0..=input.len() {
            let mut reader = ByteReader::with_options(FormatOptions::CSV.comment(comment), ParseOptions::new())?;
            let mut rows = Vec::new();
            for bytes in [&input[..split], &input[split..]] {
                let mut items = reader.push(bytes)?;
                while let Some(mut line) = items.next_matching_line(&predicate)? {
                    rows.push(line.record()?.iter().map(<[u8]>::to_vec).collect::<Vec<_>>());
                }
            }
            let mut items = reader.finish()?;
            while let Some(mut line) = items.next_matching_line(&predicate)? {
                rows.push(line.record()?.iter().map(<[u8]>::to_vec).collect::<Vec<_>>());
            }
            assert_eq!(rows, [vec![b"Boston".to_vec(), b"US".to_vec()]], "{split}");
            assert!(items.failure().is_none(), "{split}");
        }
    }
    Ok(())
}

#[test]
fn text_reads_settle_retained_headers_and_rebase_materialization_errors() -> Result<(), Box<dyn StdError>> {
    for (prefix, suffix) in [
        (b"name,value\nold,".as_slice(), b"1\nnew,2\n".as_slice()),
        (b"name,value\n\"".as_slice(), b"\xFF\",1\nnew,2\n".as_slice()),
    ] {
        let input = [prefix, suffix].concat();
        let mut reference = SliceReader::with_options(&input, FormatOptions::CSV, ParseOptions::new())?;
        let expected_result = reference.text_records().next().expect("the input contains a data record");

        let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new())?;
        {
            let mut items = reader.push(prefix)?;
            assert!(!items.read_text_record_into(&mut TextRecord::new())?);
        }
        let mut items = reader.push(suffix)?;
        let mut actual = TextRecord::new();
        let result = items.read_text_record_into(&mut actual);
        match expected_result {
            Ok(expected) => {
                assert!(result?);
                assert_eq!(actual, expected);
                assert_eq!(actual.byte_range(), expected.byte_range());
                while items.read_text_record_into(&mut TextRecord::new())? {}
            }
            Err(error) => {
                let actual = result.expect_err("the retained record contains invalid UTF-8");
                assert_eq!(actual.kind(), error.kind());
                assert_eq!(actual.location(), error.location());
                assert_eq!(
                    items
                        .read_text_record_into(&mut TextRecord::new())
                        .expect_err("the text failure is latched on the reader")
                        .kind(),
                    error.kind(),
                );
                drop(items);
                assert_eq!(reader.failure().map(Error::kind), Some(error.kind()));
            }
        }
    }
    Ok(())
}

#[test]
fn named_filters_defer_headers_across_one_byte_chunks() -> Result<(), Box<dyn StdError>> {
    let input = b"city,country\nBoston,US\n";
    let predicate = Predicate::equals("country", "US");
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new())?;
    let mut names = Vec::new();
    for bytes in input.chunks(1) {
        let mut items = reader.push(bytes)?;
        while let Some(mut line) = items.next_matching_line(&predicate)? {
            names.push(line.record()?.get(0).expect("city column").to_vec());
        }
    }
    let mut items = reader.finish()?;
    while let Some(mut line) = items.next_matching_line(&predicate)? {
        names.push(line.record()?.get(0).expect("city column").to_vec());
    }
    assert_eq!(names, [b"Boston".to_vec()]);
    assert!(items.failure().is_none());
    Ok(())
}

#[test]
fn text_reads_wait_for_retained_headers_without_changing_the_output() -> Result<(), Box<dyn StdError>> {
    for (prefix, suffix) in [
        (b"na".as_slice(), b"me\nvalue\n".as_slice()),
        (b"name\n".as_slice(), b"value\n".as_slice()),
    ] {
        let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new())?;
        assert!(!reader.is_done());
        {
            let mut items = reader.push(prefix)?;
            assert!(!items.read_text_record_into(&mut TextRecord::new())?);
        }
        let mut record = TextRecord::new();
        record.push_field("retained");
        {
            let mut items = reader.push(b"")?;
            assert!(!items.read_text_record_into(&mut record)?);
        }
        assert_eq!(record.get(0), Some("retained"));
        let mut items = reader.push(suffix)?;
        assert!(items.read_text_record_into(&mut record)?);
        assert_eq!(record.get(0), Some("value"));
        assert!(!items.read_text_record_into(&mut record)?);
    }
    Ok(())
}

#[test]
fn owned_reads_wait_for_partial_boms_and_resolve_headers() -> Result<(), Box<dyn StdError>> {
    for text in [false, true] {
        for headers in [Headers::None, Headers::FirstRecord] {
            let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(headers))?;
            let mut bytes = ByteRecord::new();
            let mut string = TextRecord::new();
            {
                let mut items = reader.push(b"\xEF")?;
                let read = if text {
                    items.read_text_record_into(&mut string)?
                } else {
                    items.read_byte_record_into(&mut bytes)?
                };
                assert!(!read);
            }
            let tail = b"\xBB\xBFname\nvalue\n";
            {
                let mut items = reader.push(tail)?;
                while if text {
                    items.read_text_record_into(&mut string)?
                } else {
                    items.read_byte_record_into(&mut bytes)?
                } {}
            }
            assert_eq!(
                if text { string.get(0).map(str::as_bytes) } else { bytes.get(0) },
                Some(b"value".as_slice())
            );
        }
    }
    Ok(())
}

#[test]
fn byte_owned_reads_resume_a_first_data_record_buffered_with_its_header() {
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new()).unwrap();
    let mut record = ByteRecord::new();
    {
        let mut items = reader.push(b"name\nva").unwrap();
        assert!(!items.read_byte_record_into(&mut record).unwrap());
    }
    let mut items = reader.push(b"lue\n").unwrap();
    assert!(items.read_byte_record_into(&mut record).unwrap());
    assert_eq!(record.get(0), Some(b"value".as_slice()));
    assert_eq!(record.byte_range(), 5..11);
    assert!(!items.read_byte_record_into(&mut record).unwrap());
}

#[test]
fn byte_owned_errors_poison_buffered_and_finished_headed_reads() {
    for (headers, prefix, suffix, invalid_byte) in [
        (Headers::None, b"a".as_slice(), b"\"bad\n".as_slice(), 1),
        (Headers::FirstRecord, b"", b"name\na\"bad\n", 6),
    ] {
        let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(headers)).unwrap();
        let mut record = ByteRecord::new();
        if !prefix.is_empty() {
            let mut items = reader.push(prefix).unwrap();
            assert!(!items.read_byte_record_into(&mut record).unwrap());
        }
        let mut items = reader.push(suffix).unwrap();
        let error = items.read_byte_record_into(&mut record).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(error.location().byte, invalid_byte);
        assert_eq!(
            items.read_byte_record_into(&mut record).unwrap_err().kind(),
            ErrorKind::UnexpectedQuote
        );
        drop(items);
        assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::UnexpectedQuote));
        assert_eq!(reader.finish().unwrap_err().kind(), ErrorKind::UnexpectedQuote);
    }

    // Also verify a failure first encountered on `finish()` is latched and replayed.
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new()).unwrap();
    let mut record = ByteRecord::new();
    {
        let mut items = reader.push(b"name\n\"unterminated").unwrap();
        assert!(!items.read_byte_record_into(&mut record).unwrap());
    }
    let mut items = reader.finish().unwrap();
    let error = items.read_byte_record_into(&mut record).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    assert_eq!(
        items.read_byte_record_into(&mut record).unwrap_err().kind(),
        ErrorKind::UnterminatedQuotedField
    );
    assert_eq!(items.failure().map(Error::kind), Some(ErrorKind::UnterminatedQuotedField));
}

#[test]
fn a_filter_resolves_a_final_header_fragment_after_finish() {
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new()).unwrap();
    {
        let mut items = reader.push(b"na").unwrap();
        assert!(items.next_line().unwrap().is_none());
    }
    {
        let mut items = reader.push(b"me").unwrap();
        assert!(items.next_line().unwrap().is_none());
    }
    assert!(reader.headers().is_none());
    let mut items = reader.finish().unwrap();
    let predicate = Predicate::equals("name", "unused");
    assert!(items.next_matching_line(&predicate).unwrap().is_none());
    assert_eq!(items.headers().unwrap().get(0), Some(b"name".as_slice()));
}

#[test]
fn named_filter_header_errors_match_the_slice_parser_and_poison_the_stream() -> Result<(), Box<dyn StdError>> {
    let input = b"\"country\"x\nUS\n";
    let mut reference = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new())?;
    let expected = reference.headers().expect_err("malformed header");
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new())?;
    let mut items = reader.push(input)?;
    let predicate = Predicate::equals("country", "US");
    let error = items.next_matching_line(&predicate).expect_err("the header is malformed");
    assert_eq!(error.kind(), expected.kind());
    assert_eq!(error.location(), expected.location());
    assert_eq!(
        items
            .next_matching_line(&predicate)
            .expect_err("the header failure is latched on the reader")
            .kind(),
        expected.kind(),
    );
    drop(items);
    assert!(reader.is_done());
    assert_eq!(reader.failure().map(Error::kind), Some(expected.kind()));
    Ok(())
}

#[test]
fn direct_text_reads_resolve_headers_before_fused_data_reads() -> Result<(), Box<dyn StdError>> {
    let input = b"name,value\nalpha,1\nbeta,2";
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new())?;
    let mut record = TextRecord::new();
    let mut rows = Vec::new();

    {
        let mut items = reader.push(input)?;
        while items.read_text_record_into(&mut record)? {
            rows.push(record.clone());
        }
    }
    let mut items = reader.finish()?;
    while items.read_text_record_into(&mut record)? {
        rows.push(record.clone());
    }

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].iter().collect::<Vec<_>>(), ["alpha", "1"]);
    assert_eq!(rows[1].iter().collect::<Vec<_>>(), ["beta", "2"]);
    assert_eq!(rows[0].byte_range(), 11..19);
    assert_eq!(rows[1].byte_range(), 19..25);
    Ok(())
}

#[test]
fn direct_text_reads_stop_after_a_failure_in_the_same_chunk() -> Result<(), Box<dyn StdError>> {
    let input = b"a\n\xFF\nc\n";
    for fail_through_line in [false, true] {
        let mut reader = unheaded_push();
        let mut record = TextRecord::new();
        let mut items = reader.push(input)?;
        assert!(items.read_text_record_into(&mut record)?);
        assert_eq!(record.iter().collect::<Vec<_>>(), ["a"]);

        let error = if fail_through_line {
            let mut line = items.next_line()?.expect("the invalid record");
            line.read_text_record_into(&mut record).expect_err("invalid UTF-8")
        } else {
            items.read_text_record_into(&mut record).expect_err("invalid UTF-8")
        };
        assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)), "{error}");

        let replay = items.read_text_record_into(&mut record).expect_err("the failure is sticky");
        assert_eq!(replay.kind(), error.kind(), "line={fail_through_line}");
        drop(items);
        assert_eq!(reader.failure().map(Error::kind), Some(error.kind()), "line={fail_through_line}");
    }
    Ok(())
}

/// A direct read entry point of [`ReaderItems`].
#[derive(Debug, Clone, Copy)]
enum DirectRead {
    Bytes,
    Text,
}

/// Read one record through `entry`, as text when it is a record.
fn read_direct<B: AsRef<[u8]>, F: CsvFormat>(items: &mut ReaderItems<'_, B, F>, entry: DirectRead) -> Result<Option<Vec<String>>, Error> {
    match entry {
        DirectRead::Bytes => {
            let mut record = ByteRecord::new();
            let read = items.read_byte_record_into(&mut record)?;
            Ok(read.then(|| record.iter().map(|field| String::from_utf8_lossy(field).into_owned()).collect()))
        }
        DirectRead::Text => {
            let mut record = TextRecord::new();
            let read = items.read_text_record_into(&mut record)?;
            Ok(read.then(|| record.iter().map(str::to_owned).collect()))
        }
    }
}

/// How a case supplies headers.
#[derive(Debug, Clone, Copy)]
enum HeaderMode {
    FirstRecord,
    None,
    Provided,
}

impl HeaderMode {
    fn headers(self) -> Headers {
        match self {
            Self::FirstRecord => Headers::FirstRecord,
            Self::None => Headers::None,
            Self::Provided => Headers::Provided(ByteRecord::from_iter([b"n".as_slice()])),
        }
    }
}

/// The fields of the first record a direct read returns, or the kind of its
/// failure.
type FirstRead = Result<&'static [&'static str], ErrorKind>;

/// The first direct read of the first chunk settles a leading byte order
/// mark and the header record, whatever `ReadBom` and `Headers` say.
#[test]
fn first_direct_read_settles_the_byte_order_mark_and_headers() -> Result<(), Box<dyn StdError>> {
    let rejected = Err(ErrorKind::RejectedBom);
    let cases: [(ReadBom, HeaderMode, &[u8], FirstRead); 12] = [
        (ReadBom::Detect, HeaderMode::None, b"\xEF\xBB\xBFa,b\n", Ok(&["a", "b"])),
        (ReadBom::Reject, HeaderMode::None, b"\xEF\xBB\xBFa,b\n", rejected),
        (ReadBom::Preserve, HeaderMode::None, b"\xEF\xBB\xBFa,b\n", Ok(&["\u{feff}a", "b"])),
        (ReadBom::Detect, HeaderMode::Provided, b"\xEF\xBB\xBFa,b\n", Ok(&["a", "b"])),
        (ReadBom::Reject, HeaderMode::Provided, b"\xEF\xBB\xBFa,b\n", rejected),
        (
            ReadBom::Preserve,
            HeaderMode::Provided,
            b"\xEF\xBB\xBFa,b\n",
            Ok(&["\u{feff}a", "b"]),
        ),
        (ReadBom::Detect, HeaderMode::FirstRecord, b"\xEF\xBB\xBFh\n1\n", Ok(&["1"])),
        (ReadBom::Reject, HeaderMode::FirstRecord, b"\xEF\xBB\xBFh\n1\n", rejected),
        (ReadBom::Preserve, HeaderMode::FirstRecord, b"h\n1\n", Ok(&["1"])),
        (ReadBom::Detect, HeaderMode::FirstRecord, b"h\n1\n", Ok(&["1"])),
        (ReadBom::Reject, HeaderMode::FirstRecord, b"h\n1\n", Ok(&["1"])),
        (ReadBom::Reject, HeaderMode::None, b"a,b\n", Ok(&["a", "b"])),
    ];

    for (read_bom, header_mode, input, expected) in cases {
        for entry in [DirectRead::Bytes, DirectRead::Text] {
            let context = format!("{entry:?} of {input:?} ({read_bom:?}, {header_mode:?})");
            let mut reader = ByteReader::with_options(
                FormatOptions::CSV.read_bom(read_bom),
                ParseOptions::new().headers(header_mode.headers()),
            )?;
            let mut items = reader.push(input)?;
            let actual = read_direct(&mut items, entry);
            match (expected, actual) {
                (Ok(fields), Ok(Some(actual))) => {
                    assert_eq!(actual, fields, "{context}");
                    assert!(read_direct(&mut items, entry)?.is_none(), "{context}");
                }
                (Err(kind), Err(error)) => assert_eq!(error.kind(), kind, "{context}"),
                (expected, actual) => panic!("{context}: expected {expected:?}, got {actual:?}"),
            }
        }
    }
    Ok(())
}

/// A failure in one chunk is sticky: a direct read or a later push replays
/// the latched error instead of returning a record.
#[test]
fn direct_reads_from_a_later_chunk_fail_after_an_earlier_failure() -> Result<(), Box<dyn StdError>> {
    let cases: [(HeaderMode, &[u8]); 3] = [
        (HeaderMode::None, b"a\n\xFF\n"),
        (HeaderMode::Provided, b"a\n\xFF\n"),
        (HeaderMode::FirstRecord, b"h\na\n\xFF\n"),
    ];
    for (header_mode, first) in cases {
        for entry in [DirectRead::Bytes, DirectRead::Text] {
            let context = format!("{entry:?} after {first:?} ({header_mode:?})");
            let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(header_mode.headers()))?;
            let mut record = TextRecord::new();
            let first_kind = {
                let mut items = reader.push(first)?;
                assert!(items.read_text_record_into(&mut record)?, "{context}");
                assert_eq!(record.iter().collect::<Vec<_>>(), ["a"], "{context}");
                let error = items.read_text_record_into(&mut record).expect_err("invalid UTF-8");
                assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)), "{context}: {error}");
                let same_chunk = read_direct(&mut items, entry).expect_err("sticky in same chunk");
                assert_eq!(same_chunk.kind(), error.kind(), "{context}");
                error.kind()
            };

            assert_eq!(reader.failure().map(Error::kind), Some(first_kind));
            let later = reader.push(b"b\n").expect_err("later push must replay latched error");
            assert_eq!(later.kind(), first_kind, "{context}");
        }
    }
    Ok(())
}

#[test]
fn unheaded_push_parser_settles_headers_from_a_growable_window() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded_push();
    let mut record = ByteRecord::new();
    {
        let mut items = reader.push(b"alpha,beta\n")?;
        // The record ends on a terminator at the very edge of the chunk, which
        // is enough to know it is whole, so it is delivered without waiting for
        // more bytes.
        items.next_line()?.expect("record").read_byte_record_into(&mut record)?;
        assert!(items.next_line()?.is_none());
    }
    assert_eq!(record.iter().collect::<Vec<_>>(), [b"alpha".as_slice(), b"beta".as_slice()]);

    let mut items = reader.finish()?;
    assert!(items.next_line()?.is_none());
    Ok(())
}

#[test]
fn push_parser_reprobes_an_overfull_unfinished_record_for_its_real_error() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(3, 100, 16)),
    )
    .expect("valid options");

    // The window has to be brought up against the limit before the chunk that
    // overflows it arrives, because only then is the record reprobed rather
    // than read straight out of the caller's bytes.
    lend(&mut reader, b"ab").expect("window fills");
    let error = lend(&mut reader, b"\"cdef").expect_err("probing the overfull record should find the syntax error");

    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 2);
}

#[test]
fn push_parser_returns_completed_records_before_a_later_error() {
    let mut reader = unheaded_push();
    let input = b"valid,row\ninvalid\"field,row\n";
    // Records completed before the malformed one are delivered first, and the
    // error is reported by the call that reaches it.
    let mut records = Vec::new();
    let error = {
        let mut items = reader.push(input).expect("push");
        drain_items(&mut items, &mut records).expect_err("later row should fail")
    };
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].iter().collect::<Vec<_>>(), [b"valid".as_slice(), b"row".as_slice()],);
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 17);
    assert_eq!(error.location().line, 2);
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::UnexpectedQuote));
    assert_eq!(
        push_finish(reader).expect_err("reader should remain failed").kind(),
        ErrorKind::UnexpectedQuote,
    );
}

#[test]
fn unterminated_quote_after_compaction_keeps_its_physical_line() {
    let mut reader = unheaded_push();
    let mut row = b"key,\"".to_vec();
    row.extend_from_slice(&[b'x'; 63]);
    row.extend_from_slice(b"\ncontinuation\"\n");
    for (first, last) in [row.split_at(17); 35] {
        push_chunk(&mut reader, first).expect("partial record");
        push_chunk(&mut reader, last).expect("completed multiline record");
    }
    let input = b"key,\"not closed\nstill not closed";
    for chunk in input.chunks(5) {
        push_chunk(&mut reader, chunk).expect("the quote may close in the next chunk");
    }
    let error = push_finish(reader).expect_err("the quote never closes");
    assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
    assert_eq!(error.location().line, 72);
    assert_eq!(error.location().record, 35);
}

#[test]
fn push_parser_tracks_quoted_crlf_and_custom_terminator_lines() {
    let input = b"first,\"a\nb\"\r\nsecond,row\nbad\"quote,x";
    for split in 0..=input.len() {
        let mut reader = unheaded_push();
        let mut error = None;
        for chunk in [&input[..split], &input[split..]] {
            if let Err(found) = push_chunk(&mut reader, chunk) {
                error = Some(found);
                break;
            }
        }
        let error = match error {
            Some(error) => error,
            None => push_finish(reader).expect_err("third record should fail"),
        };
        assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(error.location().line, 4, "split {split}");
    }

    let format = FormatOptions::CSV
        .delimiter(b',')
        .quote(b'"')
        .record_ending(RecordEnding::Byte(b'|'))
        .escape(Escape::DoubleQuote);
    let mut reader =
        ByteReader::with_options(format, ParseOptions::new().headers(Headers::None).limits(Limits::DEFAULT)).expect("valid options");
    let mut records = Vec::new();
    let error = {
        let mut items = reader.push(b"a\nb|bad\"quote|").expect("push");
        drain_items(&mut items, &mut records).expect_err("second record should fail")
    };
    assert_eq!(records.len(), 1);
    assert_eq!(error.location().line, 2);

    let format = FormatOptions::CSV.comment(Some(b'#'));
    let mut reader =
        ByteReader::with_options(format, ParseOptions::new().headers(Headers::None).limits(Limits::DEFAULT)).expect("valid options");
    let mut records = Vec::new();
    let error = {
        let mut items = reader.push(b"# ignored\n\nbad\"quote,x").expect("push");
        drain_items(&mut items, &mut records).expect_err("malformed data after ignored lines should fail")
    };
    assert_eq!(records.len(), 1, "the blank line before it is a record");
    assert_eq!(error.location().line, 3);
}

#[test]
fn compatible_push_parser_matches_slice_reader() -> Result<(), Box<dyn StdError>> {
    let input = b"a,\"b,c\",d\"e\nnext,row,last\n";
    let syntax = Syntax::Compatible(Recovery::PERMISSIVE);
    let mut expected = SliceReader::with_options(input, FormatOptions::CSV.syntax(syntax), ParseOptions::new().headers(Headers::None))?;
    let mut expected_rows = Vec::new();
    while let Some(mut line) = expected.next_line()? {
        let mut row = ByteRecord::new();
        line.read_byte_record_into(&mut row)?;
        expected_rows.push(row);
    }

    for split in 0..=input.len() {
        let mut reader = ByteReader::with_options(
            FormatOptions::CSV.syntax(syntax),
            ParseOptions::new().headers(Headers::None).limits(Limits::DEFAULT),
        )
        .expect("valid options");
        let mut actual = push_chunk(&mut reader, &input[..split])?;
        actual.extend(push_chunk(&mut reader, &input[split..])?);
        actual.extend(push_finish(reader)?);
        assert_eq!(actual, expected_rows, "split {split}");
    }
    Ok(())
}

#[test]
fn push_parser_applies_complete_named_presets_at_every_split() -> Result<(), Box<dyn StdError>> {
    let cases = [
        (
            FormatOptions::PYTHON_CSV,
            b"  first,   \"quoted\",  tail  \n".as_slice(),
            vec![vec![b"  first".to_vec(), b"quoted".to_vec(), b"tail  ".to_vec()]],
        ),
        (
            FormatOptions::TRIMMED_CSV,
            b"  first  ,\"  quoted  \"\n".as_slice(),
            vec![vec![b"first".to_vec(), b"  quoted  ".to_vec()]],
        ),
        (
            FormatOptions::COMMENTED_CSV,
            b"# ignored\n\nvalue,row\n".as_slice(),
            vec![vec![b"value".to_vec(), b"row".to_vec()]],
        ),
    ];

    for (format, input, expected) in cases {
        for split in 0..=input.len() {
            let mut reader = ByteReader::with_options(format, ParseOptions::new().headers(Headers::None).limits(Limits::DEFAULT))
                .expect("valid options");
            let mut records = push_chunk(&mut reader, &input[..split])?;
            records.extend(push_chunk(&mut reader, &input[split..])?);
            records.extend(push_finish(reader)?);
            let actual = records
                .iter()
                .map(|record| record.iter().map(<[u8]>::to_vec).collect::<Vec<_>>())
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "format {format:?}, split {split}");
        }
    }
    Ok(())
}

#[test]
fn push_parser_consumes_headers_like_the_other_parsers() -> Result<(), Box<dyn StdError>> {
    let input = b"city,population\nBoston,650706\nLondon,8982000\n";
    for split in 0..=input.len() {
        let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
        let mut records = push_chunk(&mut reader, &input[..split])?;
        records.extend(push_chunk(&mut reader, &input[split..])?);
        assert!(reader.has_headers());
        let mut items = reader.finish()?;
        drain_items(&mut items, &mut records)?;

        assert_eq!(records.len(), 2, "header row is not a data record");
        assert_eq!(
            items.headers().map(|record| record.get(0).map(<[u8]>::to_vec)),
            Some(Some(b"city".to_vec())),
            "split {split}"
        );
        assert_eq!(items.header_index("population"), Some(1));
        assert_eq!(items.header_index("missing"), None);
        // The header record still consumes index 0, matching SliceReader.
        assert_eq!(records[0].index(), 1);
        assert_eq!(records[0].get(0), Some(b"Boston".as_slice()));
        assert_eq!(records[1].get(0), Some(b"London".as_slice()));
    }
    Ok(())
}

#[test]
fn push_parser_enforces_field_count() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).field_count(FieldCount::Exact(2)),
    )?;
    // Records completed before the failure are delivered first, so the width
    // error on the boundary-ending second record is reported at finish.
    let records = push_chunk(&mut reader, b"a,b\nc,d,e\n")?;
    assert_eq!(records.len(), 1);
    let error = push_finish(reader).expect_err("the second record has three fields");
    assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 3 });
    Ok(())
}

#[test]
fn push_parser_strips_a_bom_split_across_chunks() -> Result<(), Box<dyn StdError>> {
    let input = b"\xEF\xBB\xBFcity,population\nBoston,650706\n";
    for split in 0..=input.len() {
        let mut reader = unheaded_push();
        let mut records = push_chunk(&mut reader, &input[..split])?;
        records.extend(push_chunk(&mut reader, &input[split..])?);
        records.extend(push_finish(reader)?);
        assert_eq!(records.len(), 2, "split {split}");
        assert_eq!(
            records[0].get(0),
            Some(b"city".as_slice()),
            "BOM should not survive in the first field at split {split}"
        );
    }
    Ok(())
}

#[test]
fn push_parser_rejects_a_bom_when_configured() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.read_bom(ReadBom::Reject),
        ParseOptions::new().headers(Headers::None),
    )?;
    let error = lend(&mut reader, b"\xEF\xBB\xBFcity,population\n").expect_err("a leading BOM is rejected");
    assert_eq!(error.kind(), ErrorKind::RejectedBom);
    Ok(())
}

#[test]
fn push_parser_reports_stream_absolute_positions() -> Result<(), Box<dyn StdError>> {
    let input = b"city,country\nBoston,US\nParis,FR\nDenver,US\n";

    // The slice reader defines the ground truth for offsets and locations.
    let mut slice = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
    let mut expected = Vec::new();
    while let Some(mut line) = slice.next_line()? {
        line.record()?;
        let location = slice.location();
        expected.push((location.byte, location.line, location.record));
    }

    for chunk in [1_usize, 5, 13, 1024] {
        let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
        let mut actual = Vec::new();
        for piece in input.chunks(chunk) {
            let mut items = reader.push(piece)?;
            while let Some(mut line) = items.next_line()? {
                line.record()?;
                let location = items.location();
                actual.push((location.byte, location.line, location.record));
            }
        }
        assert!(reader.has_headers());
        let mut items = reader.finish()?;
        while let Some(mut line) = items.next_line()? {
            line.record()?;
            let location = items.location();
            actual.push((location.byte, location.line, location.record));
        }
        assert_eq!(actual, expected, "positions diverged at chunk size {chunk}");
        assert!(items.failure().is_none(), "chunk size {chunk}");
        assert_eq!(items.location().byte, input.len(), "final offset at chunk size {chunk}");
        assert_eq!(
            items.headers().and_then(|headers| headers.get(1)),
            Some(b"country".as_slice()),
            "headers at chunk size {chunk}"
        );
        assert_eq!(items.header_index("city"), Some(0));
        assert_eq!(items.header_indices("country"), &[1]);
    }
    Ok(())
}

#[test]
fn push_parser_reset_starts_an_unrelated_stream() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded_push();
    let mut records = push_chunk(&mut reader, b"a,b\n")?;
    let mut items = reader.finish()?;
    drain_items(&mut items, &mut records)?;
    assert_eq!(records.len(), 1);
    assert_eq!(items.location().byte, 4);

    let mut reader = items.into_reset_reader().expect("drained finish resets reader");
    assert_eq!(reader.location().byte, 0);
    assert!(!reader.is_done());

    let mut records = push_chunk(&mut reader, b"c,d\ne,f")?;
    let mut items = reader.finish()?;
    drain_items(&mut items, &mut records)?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].get(0), Some(b"e".as_slice()));
    assert_eq!(items.location().byte, 7);

    // Also verify `reset()` directly on an unfinished reader.
    let mut reader = items.into_reset_reader().expect("drained finish resets reader");
    let first = push_chunk(&mut reader, b"x,y\n")?;
    assert_eq!(first.len(), 1);
    assert_eq!(reader.location().byte, 4);
    reader.reset();
    assert_eq!(reader.location().byte, 0);
    assert!(!reader.is_done());
    let second = push_finish_with(reader, b"p,q\n")?;
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].get(0), Some(b"p".as_slice()));
    Ok(())
}

#[test]
fn push_parser_uses_provided_headers() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new())?;
    let mut headers = ByteRecord::new();
    headers.push_field(b"city");
    headers.push_field(b"country");
    reader.set_headers(headers);

    let mut records = push_chunk(&mut reader, b"Boston,US\n")?;
    assert_eq!(reader.header_index("country"), Some(1));
    records.extend(push_finish(reader)?);
    assert_eq!(records.len(), 1, "the first record is data, not a header");
    assert_eq!(records[0].get(0), Some(b"Boston".as_slice()));
    Ok(())
}

/// Feed a whole chunk, finish the stream, and collect every record.
fn push_finish_with(mut reader: ByteReader, chunk: &[u8]) -> Result<Vec<ByteRecord>, Error> {
    let mut records = push_chunk(&mut reader, chunk)?;
    records.extend(push_finish(reader)?);
    Ok(records)
}

#[test]
fn push_parser_does_not_latch_field_count_from_a_partial_record() -> Result<(), Box<dyn StdError>> {
    // A record fed one byte at a time is speculatively parsed on every feed.
    // Those speculative parses must not settle `MatchFirst`'s width, or the
    // truncated prefix `a` would define it as one field and the whole record
    // `a,b` would then be rejected.
    let options = ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst);

    let whole = ByteReader::with_options(FormatOptions::CSV, options.clone())?;
    let expected = push_finish_with(whole, b"a,b")?;
    assert_eq!(expected.len(), 1);
    assert_eq!(expected[0].len(), 2);

    let mut split = ByteReader::with_options(FormatOptions::CSV, options)?;
    let mut records = Vec::new();
    for byte in b"a,b" {
        records.extend(push_chunk(&mut split, &[*byte])?);
    }
    records.extend(push_finish(split)?);

    assert_eq!(records, expected, "chunking changed the parse");
    Ok(())
}

// ── size limits and failure states ──────────────────────────────────────────────

/// Pushing bytes beyond a tiny record limit reports the limit breach, and
/// dropping an unfinished `ReaderItems` cancels the reader with `Cancelled`.
#[test]
fn push_parser_chunk_returns_partial_when_record_would_overflow() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(8, 8, 1024)),
    )?;
    // Draining a partial record within the limit succeeds; overflowing the
    // record limit with small fields reports `RecordTooLarge`.
    lend(&mut reader, b"a,b,c")?;
    let err = lend(&mut reader, b",d,e,f,g,h").expect_err("overflowing record fails");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 8 });

    // Dropping an undrained operation cancels the reader rather than silently
    // settling partial bytes.
    let mut cancelled = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(8, 8, 1024)),
    )?;
    drop(cancelled.push(b"abcd")?);
    assert_eq!(cancelled.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    let err = cancelled.push(b"efgh").expect_err("cancelled reader rejects push");
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    let err = cancelled.finish().expect_err("cancelled reader rejects finish");
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    Ok(())
}

/// A record whose unterminated bytes exceed the record limit is reported as
/// `RecordTooLarge`.
#[test]
fn push_parser_oversized_record_is_an_error() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 1024, 1024)),
    )
    .expect("valid options");
    // The breach at the fifth byte waits on one byte of separator lookahead,
    // so the window keeps all six bytes. The next chunk fills the window.
    let _ = lend(&mut reader, b"abcdef");
    let err = lend(&mut reader, b"xy").expect_err("record at limit should fail");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(err.location().byte, 5);
}

/// Once a reader has failed, every further push and finish replays the latched
/// original error rather than resuming or corrupting state.
#[test]
fn push_parser_failed_parser_rejects_further_chunks() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 1024, 1024)),
    )?;
    let _ = lend(&mut reader, b"abcdef");
    let initial = lend(&mut reader, b"xy").expect_err("oversized record latches failure");
    assert_eq!(initial.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::RecordTooLarge { limit: 4 }));
    let err = lend(&mut reader, b"more").expect_err("failed reader should reject further chunks");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    let err = reader.finish().expect_err("failed reader should reject finish");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    Ok(())
}

// ── BOM handling ─────────────────────────────────────────────────────────────────

/// A leading BOM is rejected as soon as it is pushed when the reader is
/// configured to reject BOMs.
#[test]
fn push_parser_bom_reject_fails_on_chunk() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.read_bom(ReadBom::Reject),
        ParseOptions::new().headers(Headers::None),
    )
    .expect("valid options");
    let bom = b"\xEF\xBB\xBFa,b\n";
    let err = lend(&mut reader, bom).expect_err("rejected BOM should fail on the pushed chunk");
    assert_eq!(err.kind(), ErrorKind::RejectedBom);
}

/// A BOM pushed in one chunk is detected and stripped from the first field.
#[test]
fn push_parser_bom_detected_and_stripped() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.read_bom(ReadBom::Detect),
        ParseOptions::new().headers(Headers::None),
    )?;
    let mut records = push_chunk(&mut reader, b"\xEF\xBB\xBFa,b\n")?;
    records.extend(push_finish(reader)?);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].get(0), Some(b"a".as_slice()));
    Ok(())
}

/// Pushing only part of a BOM prefix and then finishing must preserve the
/// incomplete prefix as ordinary field data.
#[test]
fn push_parser_bom_partial_then_finish() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.read_bom(ReadBom::Detect),
        ParseOptions::new().headers(Headers::None),
    )?;
    lend(&mut reader, b"\xEF")?; // partial BOM prefix
    let records = push_finish(reader)?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].len(), 1);
    assert_eq!(records[0].get(0), Some(b"\xEF".as_slice()));
    Ok(())
}

// ── reset ────────────────────────────────────────────────────────────────────────

/// One observation from draining a `ByteReader`: a row with its position,
/// or the failure that stopped it.
#[derive(Debug, Eq, PartialEq)]
enum ReaderEvent {
    Row(Vec<Vec<u8>>, core::ops::Range<usize>, u64, u64),
    Failure(ErrorKind, u64, u64),
}

/// Push `input` in `chunk`-sized pieces, draining each operation, and return
/// every row or failure observed along with the reset reader ready for reuse.
fn drain_events<F: CsvFormat>(mut reader: ByteReader<F>, input: &[u8], chunk: usize) -> (Vec<ReaderEvent>, ByteReader<F>) {
    let mut events = Vec::new();
    for piece in input.chunks(chunk) {
        let mut items = reader.push(piece).expect("reader not yet failed");
        if let Some(failed_kind) = collect_events(&mut items, &mut events) {
            // A failure must be sticky on both the current operation and later
            // pushes.
            let replay = items.next_line().err().expect("the failure is sticky");
            assert_eq!(replay.kind(), failed_kind);
            drop(items);
            assert!(reader.is_done());
            let later = reader.push(b"").err().expect("the failure is sticky");
            assert_eq!(later.kind(), failed_kind);
            reader.reset();
            return (events, reader);
        }
    }
    let mut items = reader.finish().expect("reader not yet failed");
    if let Some(failed_kind) = collect_events(&mut items, &mut events) {
        let replay = items.next_line().err().expect("the failure is sticky");
        assert_eq!(replay.kind(), failed_kind);
    }
    let reset = items.into_reset_reader().expect("drained finish resets reader");
    (events, reset)
}

/// Drain one `ReaderItems`, recording every row it completes and the first
/// failure it reports.
fn collect_events<B: AsRef<[u8]>, F: CsvFormat>(items: &mut ReaderItems<'_, B, F>, events: &mut Vec<ReaderEvent>) -> Option<ErrorKind> {
    loop {
        match items.next_line() {
            Ok(Some(mut line)) => match line.record() {
                Ok(record) => events.push(ReaderEvent::Row(
                    record.iter().map(<[u8]>::to_vec).collect(),
                    record.byte_range(),
                    record.index(),
                    0,
                )),
                Err(error) => {
                    let location = error.location();
                    events.push(ReaderEvent::Failure(error.kind(), location.line, location.record));
                    return Some(error.kind());
                }
            },
            Ok(None) => return None,
            Err(error) => {
                let location = error.location();
                events.push(ReaderEvent::Failure(error.kind(), location.line, location.record));
                return Some(error.kind());
            }
        }
    }
}

/// Draining a reader, resetting it, and replaying must be indistinguishable
/// from feeding a reader that was never used, including the positions and
/// the errors reported.
#[test]
fn a_reset_parser_behaves_exactly_like_a_fresh_one() {
    let inputs: [&[u8]; 6] = [
        b"city,pop\nBoston,650706\nLondon,8982000\n",
        b"a,b\n1,2\n3,4",
        b"a,b\n\"x,y\",\"q\"\"r\"\n",
        b"a,b\n1,2,3\n",
        b"a,b\n\"unterminated\n",
        b"",
    ];

    for chunk in [1, 3, 64] {
        for warmup in inputs {
            for replay in inputs {
                let fresh = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
                let (expected, fresh_reset) = drain_events(fresh, replay, chunk);

                let reused = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
                let (_, reused) = drain_events(reused, warmup, chunk);
                let (actual, reused_reset) = drain_events(reused, replay, chunk);

                assert_eq!(
                    actual, expected,
                    "reset after {warmup:?} diverged replaying {replay:?} in {chunk}-byte feeds",
                );
                assert_eq!(
                    reused_reset.is_done(),
                    fresh_reset.is_done(),
                    "reset after {warmup:?} left a different done state for {replay:?}",
                );
            }
        }
    }
}

/// A reset reader bounds owned reads of quoted fields by the field limit, as
/// a fresh one does.
#[test]
#[cfg_attr(
    miri,
    ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests retain Miri boundary coverage"
)]
fn a_reset_push_parser_still_rejects_an_oversized_field() -> Result<(), Box<dyn StdError>> {
    let limit = Limits::DEFAULT.max_field_bytes;
    let quoted = [&b"\""[..], &vec![b'a'; limit + 1], b"\""].concat();
    for (format, delimiter) in [(FormatOptions::CSV, b','), (FormatOptions::TSV, b'\t')] {
        let leading = [quoted.as_slice(), b"\nb\n"].concat();
        let interior = [&b"x"[..], &[delimiter], &quoted, b"\nb\n"].concat();
        for (shape, oversized) in [("leading", leading), ("interior", interior)] {
            for reset in [false, true] {
                let mut reader = ByteReader::with_options(format, ParseOptions::new().headers(Headers::None))?;
                if reset {
                    assert_eq!(push_chunk(&mut reader, b"x\n")?.len(), 1);
                    reader.reset();
                }
                let error = push_chunk(&mut reader, &oversized).expect_err("the field is too large");
                assert_eq!(
                    error.kind(),
                    ErrorKind::FieldTooLarge { limit },
                    "{shape} quoted field, delimiter {delimiter}, reset {reset}",
                );
            }
        }
    }
    Ok(())
}

/// `reset()` and `into_reset_reader()` clear state so a new, unrelated stream
/// can be pushed.
#[test]
fn push_parser_reset_clears_state() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded_push();
    lend(&mut reader, b"a,b\nc,d\n")?;
    let (_, mut reader) = push_finish_and_reset(reader)?;

    let mut records = push_chunk(&mut reader, b"x,y\n")?;
    records.extend(push_finish(reader)?);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].get(0), Some(b"x".as_slice()));
    Ok(())
}

/// After a reset, pushing the same bytes again yields the same records,
/// showing that internal buffers are reused rather than left dirty.
#[test]
fn push_parser_reset_reuses_buffers() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded_push();
    let data = b"a,b\nc,d\n";
    let _ = push_chunk(&mut reader, data)?;
    let (_, mut reader) = push_finish_and_reset(reader)?;

    let mut count = push_chunk(&mut reader, data)?.len();
    count += push_finish(reader)?.len();
    assert_eq!(count, 2);
    Ok(())
}

/// Resetting with `Headers::Provided` reinstalls the provided header record
/// for the next stream.
#[test]
fn push_parser_reset_with_provided_headers() -> Result<(), Box<dyn StdError>> {
    let mut headers = ByteRecord::new();
    headers.push_field(b"name");
    let options = ParseOptions::new().headers(Headers::Provided(headers));
    let mut reader = ByteReader::with_options(FormatOptions::CSV, options).expect("valid options");
    let data = b"Alice\nBob\n";
    let first = push_chunk(&mut reader, data)?;
    assert_eq!(first.len(), 2);
    let (_, mut reader) = push_finish_and_reset(reader)?;
    assert_eq!(reader.header_index("name"), Some(0));
    let mut second = push_chunk(&mut reader, b"Carol\n")?;
    second.extend(push_finish(reader)?);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].get(0), Some(b"Carol".as_slice()));
    Ok(())
}

/// Resetting reinstalls the configured headers, and a `MatchFirst` width has
/// to be re-derived from those headers before the next stream starts.
#[test]
fn resetting_a_push_parser_reinstalls_a_provided_header_width() -> Result<(), Box<dyn StdError>> {
    let headers = {
        let mut record = ByteRecord::new();
        record.push_field(b"a");
        record.push_field(b"b");
        record.push_field(b"c");
        record
    };

    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new()
            .headers(Headers::Provided(headers))
            .field_count(FieldCount::MatchFirst),
    )?;

    let widths = |records: &[ByteRecord]| -> usize {
        for record in records {
            assert_eq!(record.len(), 3);
        }
        records.len()
    };

    let mut records = widths(&push_chunk(&mut reader, b"1,2,3\n4,5,6\n")?);
    let (tail, mut reader) = push_finish_and_reset(reader)?;
    records += widths(&tail);
    assert_eq!(records, 2);

    let mut reset = push_chunk(&mut reader, b"7,8,9\n")?;
    reset.extend(push_finish(reader)?);
    assert_eq!(widths(&reset), 1, "the reset stream reuses the width");

    let mut widened = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new()
            .headers(Headers::Provided({
                let mut record = ByteRecord::new();
                record.push_field(b"a");
                record.push_field(b"b");
                record
            }))
            .field_count(FieldCount::MatchFirst),
    )?;
    assert_eq!(push_chunk(&mut widened, b"1,2,3\n")?, Vec::<ByteRecord>::new());
    let mut items = widened.finish()?;
    let mut record = ByteRecord::new();
    let mut line = items.next_line()?.expect("a record");
    let error = line
        .read_byte_record_into(&mut record)
        .expect_err("three fields do not match a two-field header");
    assert!(
        matches!(error.kind(), ErrorKind::FieldCountMismatch { .. }),
        "expected a width mismatch, got {error:?}"
    );
    Ok(())
}

// ── headers ──────────────────────────────────────────────────────────────────────

/// Before any chunk is pushed, headers are unresolved and report as absent
/// rather than panicking.
#[test]
fn push_parser_headers_before_settling_returns_none() {
    let reader = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
    assert!(reader.headers().is_none());
    let mut r2 = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
    assert!(r2.header_index("city").is_none());
    assert_eq!(r2.header_indices("city"), []);
}

/// Once the header record has been consumed, `headers`, `header_index`, and
/// `header_indices` report it.
#[test]
fn push_parser_headers_after_settling() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
    {
        let mut items = reader.push(b"city,pop\nBoston,1\nLondon,2\n")?;
        assert!(items.next_line()?.is_some());
        assert!(items.next_line()?.is_some());
        assert!(items.next_line()?.is_none());
    }
    let headers = reader.headers().expect("headers after settlement");
    assert_eq!(headers.get(0), Some(b"city".as_slice()));
    assert_eq!(reader.header_index("city"), Some(0));
    assert_eq!(reader.header_indices("pop"), [1]);
    Ok(())
}

/// `header_index`, `header_indices`, and `set_headers` all agree once headers
/// have been established from the data stream.
#[test]
fn push_parser_header_api() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new()).expect("valid options");
    let _ = push_chunk(&mut reader, b"city,pop,city\nParis,2M,Paris\nTokyo,14M,Tokyo\n")?;
    assert!(reader.has_headers());
    assert_eq!(reader.header_index("pop"), Some(1));
    assert_eq!(reader.header_indices("city"), &[0, 2]);
    // set_headers replaces the lookup.
    let mut hdrs = ByteRecord::new();
    hdrs.push_field(b"country");
    hdrs.push_field(b"iso");
    reader.set_headers(hdrs);
    assert_eq!(reader.header_index("iso"), Some(1));
    Ok(())
}

// ── pushdown filtering ───────────────────────────────────────────────────────────

/// A finishing stream's `next_matching_line` finds an unterminated trailing
/// record flushed at EOF.
#[test]
fn push_parser_advance_with_filter_finished_stream() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
    let pred = Predicate::equals("city", "London");
    {
        let mut items = reader.push(b"city,pop\nBoston,1\nLondon,2")?;
        assert!(items.next_matching_line(&pred)?.is_none());
    }
    let mut items = reader.finish()?;
    let mut found = items.next_matching_line(&pred)?.expect("London matches");
    assert_eq!(found.record()?.iter().collect::<Vec<_>>(), [b"London".as_slice(), b"2"]);
    assert!(items.next_matching_line(&pred)?.is_none());
    Ok(())
}

/// A predicate naming a column absent from the headers matches nothing,
/// whether or not the stream has finished.
#[test]
fn push_parser_advance_with_filter_named_header_not_found() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
    let pred = Predicate::equals("missing_col", "Boston");
    {
        let mut items = reader.push(b"city,pop\nBoston,1")?;
        assert!(items.next_matching_line(&pred)?.is_none());
    }
    let mut items = reader.finish()?;
    assert!(items.next_matching_line(&pred)?.is_none());
    Ok(())
}

/// The same missing-column case is checked before the stream finishes too.
#[test]
fn push_parser_advance_with_filter_not_finished_column_name_not_found() -> Result<(), Box<dyn StdError>> {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).expect("reader");
    let mut items = reader.push(b"city,pop\nBoston,1\nLondon,2\n")?;
    let pred = Predicate::equals("missing_col", "Boston");
    let result = items.next_matching_line(&pred)?;
    assert!(result.is_none());
    Ok(())
}

/// A finished reader that has already failed replays the latched error from
/// `next_matching_line` rather than resuming.
#[test]
fn push_parser_advance_with_filter_finished_already_failed() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 4, 1024)),
    )
    .expect("valid options");
    {
        let mut items = reader.push(b"abcde").expect("push within window bound");
        assert!(items.next_line().expect("unterminated tail").is_none());
    }
    // Trigger a failure (field too large) at EOF.
    let mut items = reader.finish().expect("finish");
    let failure = match items.next_line() {
        Ok(Some(mut line)) => line.record().expect_err("oversized field"),
        Err(error) => error,
        Ok(None) => panic!("expected limit error at finish"),
    };
    assert_eq!(failure.kind(), ErrorKind::FieldTooLarge { limit: 4 });
    // Operation is now failed; next_matching_line replays the latched error.
    let pred = Predicate::equals(0, "x");
    let err = items.next_matching_line(&pred).expect_err("failed reader");
    assert_eq!(err.kind(), failure.kind());
}

// ── done ────────────────────────────────────────────────────────────────────────

/// `is_done` reports pending data as not done, a failed reader as done, and
/// `into_reset_reader()` returns a fresh not-done reader after finish + drain.
#[test]
fn push_parser_is_done_after_finish_and_drain() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded_push();
    lend(&mut reader, b"a,b\n")?;
    assert!(!reader.is_done());
    let mut items = reader.finish()?;
    assert!(items.next_line()?.is_none());
    let mut reset = items.into_reset_reader().expect("drained finish resets reader");
    assert!(!reset.is_done());

    let _ = lend(&mut reset, b"bad\"quote\n").expect_err("syntax error");
    assert!(reset.is_done());
    Ok(())
}

// ── chunk-boundary dialects ──────────────────────────────────────────────────────

/// A CRLF-terminated stream is parsed identically no matter where the chunk
/// boundary falls.
#[test]
fn push_parser_handles_crlf_dialect_across_chunk_boundaries() -> Result<(), Box<dyn StdError>> {
    let format = FormatOptions::CSV.record_ending(RecordEnding::CrLf);
    let input = b"a,b\r\nc,d\r\n";
    for split in 0..=input.len() {
        let mut reader = ByteReader::with_options(format, ParseOptions::new().headers(Headers::None)).expect("valid options");
        let mut records: Vec<ByteRecord> = Vec::new();
        for chunk in [&input[..split], &input[split..]] {
            records.extend(push_chunk(&mut reader, chunk)?);
        }
        records.extend(push_finish(reader)?);
        assert_eq!(records.len(), 2, "split={split}");
        assert_eq!(records[0].iter().collect::<Vec<_>>(), [b"a", b"b"]);
        assert_eq!(records[1].iter().collect::<Vec<_>>(), [b"c", b"d"]);
    }
    Ok(())
}

/// The `MySQL` dialect's backslash escapes and NULL marker survive a chunk
/// boundary at any byte.
#[test]
fn push_parser_handles_mysql_dialect_across_chunk_boundaries() -> Result<(), Box<dyn StdError>> {
    let input = b"hel\\nlo\tworld\n\\N\tval\n";
    for split in 0..=input.len() {
        let mut reader = ByteReader::with_options(FormatOptions::MYSQL, ParseOptions::new().headers(Headers::None)).expect("valid options");
        let mut records: Vec<ByteRecord> = Vec::new();
        for chunk in [&input[..split], &input[split..]] {
            records.extend(push_chunk(&mut reader, chunk)?);
        }
        records.extend(push_finish(reader)?);
        assert_eq!(records.len(), 2, "split={split}");
        assert_eq!(records[0].get(0), Some(b"hel\nlo".as_slice()));
        assert_eq!(records[1].is_null(0), Some(true), "split={split}");
        assert_eq!(records[1].get(1), Some(b"val".as_slice()));
    }
    Ok(())
}

/// A record split anywhere across a header-bearing stream still yields the
/// expected two data records.
#[test]
fn push_parser_exercises_advance_window_with_headers() -> Result<(), Box<dyn StdError>> {
    let input = b"name,age\nAlice,30\nBob,25\n";
    for split in 0..=input.len() {
        let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new()).expect("valid options");
        let mut records: Vec<ByteRecord> = Vec::new();
        for chunk in [&input[..split], &input[split..]] {
            records.extend(push_chunk(&mut reader, chunk)?);
        }
        records.extend(push_finish(reader)?);
        assert_eq!(records.len(), 2, "split={split}");
    }
    Ok(())
}

/// A blank record in the middle of the stream is skipped even when the chunks
/// are split around it.
#[test]
fn push_parser_blank_records_skip_across_chunk_boundaries() -> Result<(), Box<dyn StdError>> {
    let input = b"a,b\n\nc,d\n";
    for size in 1..=input.len() {
        let mut reader = ByteReader::with_options(
            FormatOptions::CSV.blank_records(BlankRecords::Skip),
            ParseOptions::new().headers(Headers::None),
        )
        .expect("valid options");
        let mut records = Vec::new();
        for chunk in input.chunks(size) {
            records.extend(push_chunk(&mut reader, chunk)?);
        }
        records.extend(push_finish(reader)?);
        assert_eq!(records.len(), 2, "chunk size={size}");
        assert_eq!(records[0].iter().collect::<Vec<_>>(), [b"a", b"b"]);
        assert_eq!(records[1].iter().collect::<Vec<_>>(), [b"c", b"d"]);
    }
    Ok(())
}

/// Pushing data three bytes at a time still restores the cursor correctly
/// across a quoted field that spans a newline.
#[test]
fn push_parser_restores_cursor_on_truncated_window() -> Result<(), Box<dyn StdError>> {
    let input = b"\"multi\nline\"\ncontinuation\n";
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options");
    let mut records: Vec<ByteRecord> = Vec::new();
    for chunk in input.chunks(3) {
        records.extend(push_chunk(&mut reader, chunk)?);
    }
    records.extend(push_finish(reader)?);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].get(0), Some(b"multi\nline".as_slice()));
    Ok(())
}

/// Pushing many records in a single chunk still delivers every one, both
/// before and after `finish`.
#[test]
fn push_parser_processes_many_records() -> Result<(), Box<dyn StdError>> {
    let mut data = Vec::new();
    for i in 0..20u32 {
        data.extend_from_slice(format!("row{i},value{i}\n").as_bytes());
    }
    data.extend_from_slice(b"target,special\n");

    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options");
    let mut records = Vec::new();
    {
        let mut items = reader.push(&data)?;
        drain_items(&mut items, &mut records)?;
    }

    let mut count = records.len();
    count += push_finish(reader)?.len();
    assert_eq!(count, 21);
    Ok(())
}

// ─── Resumable incomplete-record parsing ───────────────────────────────────
//
// Feeding a record in tiny fixed-size chunks re-grows its window many times.
// The resume checkpoint must let the reader pick up where the previous window
// left off, reassembling exactly what the slice reader reads from the whole
// input, and it must stay correct for a record far larger than any one chunk.

/// A parse reduced to what a caller observes: each record's fields and index,
/// or the kind of the error that stopped it.
type Reduced = Result<Vec<(Vec<Vec<u8>>, u64)>, ErrorKind>;

/// The slice reader's reading of `input`, reduced to fields and index, or its
/// stopping error kind.
fn slice_reference(input: &[u8]) -> Reduced {
    (|| {
        let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
        let mut out = Vec::new();
        while let Some(mut line) = reader.next_line()? {
            let mut record = ByteRecord::new();
            line.read_byte_record_into(&mut record)?;
            out.push((record.iter().map(<[u8]>::to_vec).collect(), record.index()));
        }
        Ok(out)
    })()
    .map_err(|error: Error| error.kind())
}

/// The chunked reader's reading of `input` fed in fixed-size chunks, reduced
/// the same way.
fn push_reference(input: &[u8], chunk_size: usize) -> Reduced {
    (|| {
        let mut reader = unheaded_push();
        let mut out = Vec::new();
        let push = |records: Vec<ByteRecord>, out: &mut Vec<(Vec<Vec<u8>>, u64)>| {
            for record in records {
                out.push((record.iter().map(<[u8]>::to_vec).collect(), record.index()));
            }
        };
        for chunk in input.chunks(chunk_size.max(1)) {
            push(push_chunk(&mut reader, chunk)?, &mut out);
        }
        push(push_finish(reader)?, &mut out);
        Ok(out)
    })()
    .map_err(|error: Error| error.kind())
}

/// Every tiny chunk size reassembles what the slice reader read.
#[test]
fn push_parser_resume_matches_the_slice_parser_in_tiny_chunks() {
    let corpus: &[&[u8]] = &[
        b"a,b,c\nd,e,f\n",
        b"\"a\nb\",second\nthird,fourth\n",
        b"\"a,b\",\"c\"\"d\"\ne,f\n",
        b"one,\"two\",three\nfour,\"five\",six\n",
        b"trailing,no,newline",
        b"\"unterminated,quote\n",
        b"\"multi\r\nline\",x\ny,z\n",
    ];
    for input in corpus {
        let expected = slice_reference(input);
        for size in [1_usize, 2, 3, 5, 8] {
            let actual = push_reference(input, size);
            assert_eq!(actual, expected, "size={size} input={:?}", String::from_utf8_lossy(input));
        }
    }
}

/// A quoted field much larger than any chunk, fed one byte at a time, still
/// reads out whole and matches the oracle.
#[test]
fn push_parser_resume_keeps_a_huge_record_correct() {
    let mut input = Vec::new();
    input.extend_from_slice(b"\"");
    for index in 0..30_000_u32 {
        match index % 4 {
            0 => input.extend_from_slice(b"\n"),
            1 => input.extend_from_slice(b"\"\""),
            _ => input.push(b'a' + u8::try_from(index % 26).expect("fits")),
        }
    }
    input.extend_from_slice(b"\",tail\nnext,row\n");

    let expected = slice_reference(&input);
    let actual = push_reference(&input, 1);
    assert_eq!(actual, expected);
    assert!(matches!(expected, Ok(ref rows) if rows.len() == 2));
}

/// A record-limit breach discovered while settling a trailing record (whether
/// absorbed across chunks or trailing inside a borrowed chunk) reports its
/// limit and location accurately and latches that error on the reader.
#[test]
fn push_parser_reports_a_breach_discovered_while_settling() {
    // Absorbed across chunks: partial record in window, next chunk overflows.
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 1024, 1024)),
    )
    .expect("valid options");
    lend(&mut reader, b"ab").expect("partial record is accepted");
    let err = lend(&mut reader, b"cdefghij").expect_err("absorbed breach should surface");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(err.location().byte, 5);
    assert_eq!(reader.failure().map(Error::kind), Some(ErrorKind::RecordTooLarge { limit: 4 }));

    // Borrowed chunk with a complete first record followed by an oversized
    // unterminated trailing record that breaches the limit while settling.
    let mut borrowed = ByteReader::with_options(
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 1024, 1024)),
    )
    .expect("valid options");
    let mut records = Vec::new();
    let err = {
        let mut items = borrowed.push(b"a,b\ncdefghij").expect("push");
        drain_items(&mut items, &mut records).expect_err("settling tail should breach limit")
    };
    assert_eq!(records.len(), 1);
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(err.location().byte, 9);
    assert_eq!(borrowed.failure().map(Error::kind), Some(ErrorKind::RecordTooLarge { limit: 4 }));
}

#[test]
fn test_push_parser_static_new_and_borrowed_bom() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).unwrap();
    let mut items = reader.push(b"col1,col2\nval1,val2\n").unwrap();
    let mut line1 = items.next_line().unwrap().unwrap();
    assert_eq!(line1.record().unwrap().get_str(0).unwrap(), Some("col1"));
    let mut line2 = items.next_line().unwrap().unwrap();
    assert_eq!(line2.record().unwrap().get_str(0).unwrap(), Some("val1"));
    assert!(items.next_line().unwrap().is_none());
}
