// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
#[cfg(any(test, feature = "index"))]
use crate::config::Recovery;
#[cfg(not(any(test, feature = "index")))]
use crate::config::{FieldCount, Headers};
use crate::encoding::{DecodeRecord, FusedFields};
use crate::format::Csv;

#[test]
fn steady_state_plain_lines_and_eof_do_not_reenter_the_general_advance_path() {
    let mut reader = SliceReader::<Csv>::new(
        b"a\nb\n",
        ParseOptions::new().headers(Headers::None).field_count(FieldCount::Flexible),
    )
    .unwrap();
    assert_eq!(reader.next_line().unwrap().unwrap().record().unwrap().get(0), Some(b"a".as_slice()));
    SLOW_LINE_CALLS.set(0);
    assert_eq!(reader.next_line().unwrap().unwrap().record().unwrap().get(0), Some(b"b".as_slice()));
    assert_eq!(SLOW_LINE_CALLS.get(), 0);
    assert!(reader.next_line().unwrap().is_none());
    assert_eq!(SLOW_LINE_CALLS.get(), 0);
}

#[test]
fn seeking_after_a_failed_first_width_discovery_replays_the_latched_error() {
    let mut reader = SliceReader::<Csv>::new(
        b"ba\"d\n",
        ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
    )
    .unwrap();
    let first = reader.next_line().unwrap().unwrap().record().unwrap_err();
    assert_eq!(first.kind(), ErrorKind::UnexpectedQuote);
    let second = reader.seek(Location::START).unwrap_err();
    assert_eq!(second.kind(), first.kind());
    assert_eq!(second.location(), first.location());
    assert_eq!(second.to_string(), first.to_string());
}

#[cfg(any(test, feature = "index"))]
#[test]
fn indexed_default_construction_skips_generic_selection_and_all_valid_offsets_skip_reseeking() {
    let input = b"a\nb\n";
    for (byte, expected) in [(0, Some(b"a".as_slice())), (2, Some(b"b".as_slice())), (4, None)] {
        let location = Location {
            byte,
            line: 7,
            record: 3,
            field: 0,
        };
        let selections = Engine::parser_selection_count();
        let mut reader = SliceReader::<Dynamic>::build_at_indexed(input, FormatOptions::CSV, Limits::DEFAULT, location).unwrap();
        assert_eq!(Engine::parser_selection_count(), selections);
        assert_eq!(reader.location(), location);
        match reader.next_line().unwrap() {
            Some(mut line) => assert_eq!(line.record().unwrap().get(0), expected),
            None => assert_eq!(expected, None),
        }
        SEEK_REPOSITIONS.set(0);
        let reader = SliceReader::<Dynamic>::build_at(
            input,
            FormatOptions::CSV.read_bom(ReadBom::Preserve),
            ParseOptions::new().headers(Headers::None).field_count(FieldCount::Flexible),
            location,
        )
        .unwrap();
        assert_eq!(reader.location(), location);
        assert_eq!(SEEK_REPOSITIONS.get(), 0);
    }
}

#[cfg(any(test, feature = "index"))]
#[test]
fn indexed_construction_preserves_custom_delimiter_quote_and_null_policies() {
    for (format, input, first, second, null) in [
        (
            FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
            b"a\"x,b\n".as_slice(),
            b"a\"x".as_slice(),
            b"b".as_slice(),
            false,
        ),
        (
            FormatOptions::CSV.delimiter(b'x'),
            b"axb\n".as_slice(),
            b"a".as_slice(),
            b"b".as_slice(),
            false,
        ),
        (
            FormatOptions::CSV.delimiter(b'\0'),
            b"a\0b\n".as_slice(),
            b"a".as_slice(),
            b"b".as_slice(),
            false,
        ),
        (
            FormatOptions::CSV.quote(b'x'),
            b"xa,bx,c\n".as_slice(),
            b"a,b".as_slice(),
            b"c".as_slice(),
            false,
        ),
        (
            FormatOptions::CSV.quote(b'\0'),
            b"\0a,b\0,c\n".as_slice(),
            b"a,b".as_slice(),
            b"c".as_slice(),
            false,
        ),
        (
            FormatOptions::CSV.nulls(Nulls::Mysql),
            b"\\N,b\n".as_slice(),
            b"".as_slice(),
            b"b".as_slice(),
            true,
        ),
    ] {
        let mut reader = SliceReader::<Dynamic>::build_at_indexed(input, format, Limits::DEFAULT, Location::START).unwrap();
        let mut line = reader.next_line().unwrap().unwrap();
        let record = line.record().unwrap();
        assert_eq!(record.len(), 2);
        assert_eq!(record.get(0), Some(first));
        assert_eq!(record.get(1), Some(second));
        assert_eq!(record.is_null(0), Some(null));
    }
}

struct Reject;
impl<'record> DecodeSink<'record> for Reject {
    type Output = ();
    const CAN_FUSE: bool = false;
    fn absorb_fused(self, _: &FusedFields<'record>) -> Result<(), Error> {
        Err(Error::new(ErrorKind::Encode, Location::START))
    }
    fn absorb<R: DecodeRecord<'record> + ?Sized>(self, _: &R) -> Result<(), Error> {
        Err(Error::new(ErrorKind::Encode, Location::START))
    }
}

#[test]
fn latched_failures_propagate_from_headers_mapping_decode_and_parallel_surface() {
    let mut reader = SliceReader::<Csv>::new(b"value\n", ParseOptions::new().headers(Headers::None)).unwrap();
    let mapping = reader.resolve_optional_typed_mapping(&["name"], &[]).unwrap();
    assert!(reader.advance().unwrap());
    let error = reader.decode_with_mapping(&mapping, Reject).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Encode);
    assert_eq!(reader.failure().unwrap().kind(), error.kind());
    assert_eq!(reader.headers().unwrap_err().kind(), error.kind());
    assert_eq!(reader.header_index("name").unwrap_err().kind(), error.kind());
    assert_eq!(reader.header_indices("name").unwrap_err().kind(), error.kind());
    assert_eq!(
        reader.resolve_optional_typed_mapping(&["name"], &[]).unwrap_err().kind(),
        error.kind()
    );
    assert_eq!(reader.decode_with_mapping(&mapping, Reject).unwrap_err().kind(), error.kind());
    assert_eq!(reader.next_line().unwrap_err().kind(), error.kind());
    #[cfg(any(test, feature = "parallel"))]
    assert_eq!(
        reader.read_next_byte_record_into(&mut ByteRecord::new()).unwrap_err().kind(),
        error.kind()
    );
}

#[test]
fn duplicate_header_filter_errors_are_recoverable() {
    let mut reader = SliceReader::<Csv>::new(b"a,a\nx,y\n", ParseOptions::new()).unwrap();
    assert_eq!(
        reader
            .next_matching_line(&Predicate::equals("a", b"x".to_vec()))
            .unwrap_err()
            .kind(),
        ErrorKind::DuplicateHeader
    );
    assert!(reader.failure().is_none());
    assert!(reader.next_line().unwrap().is_some());
}

#[test]
fn syntax_filter_errors_latch() {
    let mut reader = SliceReader::<Csv>::new(b"ba\"d\n", ParseOptions::new().headers(Headers::None)).unwrap();
    let error = reader.next_matching_line(&Predicate::equals(0, b"bad".to_vec())).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(reader.failure().unwrap().kind(), error.kind());
}

#[test]
fn seek_replay_preserves_multiline_byte_line_and_record_coordinates() {
    let input = b"\"one\ntwo\"\nthree\nfour\n";
    let mut original = SliceReader::<Csv>::new(input, ParseOptions::new().headers(Headers::None)).unwrap();
    let mut expected = Vec::new();
    loop {
        let start = original.location();
        let Some(mut line) = original.next_line().unwrap() else {
            break;
        };
        let field = line.record().unwrap().get(0).unwrap().to_vec();
        expected.push((start, field, original.location()));
    }
    assert_eq!(expected.len(), 3);
    assert_eq!(
        expected[1].0,
        Location {
            byte: 10,
            line: 3,
            record: 1,
            field: 0,
        }
    );

    let mut replayed = SliceReader::<Csv>::new(input, ParseOptions::new().headers(Headers::None)).unwrap();
    assert!(replayed.next_line().unwrap().is_some());
    replayed.seek(expected[1].0).unwrap();
    assert_eq!(replayed.location(), expected[1].0);
    let mut actual = Vec::new();
    loop {
        let start = replayed.location();
        let Some(mut line) = replayed.next_line().unwrap() else {
            break;
        };
        let field = line.record().unwrap().get(0).unwrap().to_vec();
        actual.push((start, field, replayed.location()));
    }
    assert_eq!(actual, &expected[1..]);
}

#[test]
fn seek_settles_match_first_before_repositioning_and_can_fail_during_rediscovery() {
    let mut reader = SliceReader::<Csv>::new(
        b"ba\"d\nnext\n",
        ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
    )
    .unwrap();
    assert_eq!(reader.seek(Location::START).unwrap_err().kind(), ErrorKind::UnexpectedQuote);
    let mut reader = SliceReader::<Csv>::new(b"good\nnext\n", ParseOptions::new()).unwrap();
    assert!(reader.headers().unwrap().is_some());
    reader.input = b"ba\"d\nnext\n";
    assert_eq!(reader.seek(Location::START).unwrap_err().kind(), ErrorKind::UnexpectedQuote);
}

#[cfg(any(test, feature = "index"))]
#[test]
fn indexed_construction_preserves_nondefault_trimming_blanks_and_multibyte_separators() {
    for (format, input, expected) in [
        (
            FormatOptions::CSV.trim(Whitespace::ALL),
            b"  value  \n".as_slice(),
            b"value".as_slice(),
        ),
        (
            FormatOptions::CSV.blank_records(BlankRecords::Skip),
            b"\nvalue\n".as_slice(),
            b"value".as_slice(),
        ),
    ] {
        let mut reader = SliceReader::<Dynamic>::build_at_indexed(input, format, Limits::default(), Location::START).unwrap();
        assert_eq!(reader.next_line().unwrap().unwrap().record().unwrap().get(0), Some(expected));
    }
    #[cfg(any(test, feature = "multibyte"))]
    {
        let mut reader = SliceReader::<Dynamic>::build_at_indexed(
            b"a,;b\n",
            FormatOptions::CSV.delimiter_sequence(b",;"),
            Limits::default(),
            Location::START,
        )
        .unwrap();
        let mut line = reader.next_line().unwrap().unwrap();
        let record = line.record().unwrap();
        assert_eq!(record.get(0), Some(b"a".as_slice()));
        assert_eq!(record.get(1), Some(b"b".as_slice()));
    }
}

#[cfg(any(test, feature = "index"))]
#[test]
fn indexed_fallback_propagates_invalid_configuration_even_for_invalid_locations() {
    let options = ParseOptions::new().headers(Headers::None).field_count(FieldCount::Flexible);
    let invalid = Location {
        field: 1,
        ..Location::START
    };
    let error = SliceReader::<Dynamic>::build_at(b"a\n", FormatOptions::CSV.delimiter(b'"'), options, invalid).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert!(error.to_string().contains("delimiter and quote must be distinct"));
    let mut reader = SliceReader::<Dynamic>::build_at_indexed(
        b"a\n",
        FormatOptions::CSV,
        Limits::default(),
        Location {
            byte: 2,
            line: 2,
            record: 1,
            field: 0,
        },
    )
    .unwrap();
    assert!(reader.next_line().unwrap().is_none());
}
