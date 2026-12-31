// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::config::{FormatOptions, Headers, Limits, ParseOptions};

fn stream(format: FormatOptions, headers: Headers) -> StreamCore {
    StreamCore::new(ParseOptions::new().headers(headers).into_settings(format).expect("valid settings"))
}

#[test]
fn seeking_before_discovery_rebases_headers_once_and_preserves_the_cached_range() {
    let mut s = stream(FormatOptions::CSV, Headers::FirstRecord);
    s.prepare_seek(Location {
        byte: 2,
        line: 2,
        record: 1,
        field: 0,
    })
    .unwrap();
    let mut record = ByteRecord::new();
    let input = b"h\nx\n";
    assert!(matches!(
        s.step_read_byte_record(input, true, &mut record).unwrap(),
        Advance::Record
    ));
    assert_eq!(record.get(0), Some(b"x".as_slice()));
    assert_eq!(s.core.header_record().unwrap().byte_range(), 2..4);
    assert!(s.step_headers(input, true).unwrap());
    assert_eq!(s.core.header_record().unwrap().byte_range(), 2..4);
}

#[test]
fn resetting_after_a_header_override_rediscovers_the_next_stream_header() {
    let mut s = stream(FormatOptions::CSV, Headers::FirstRecord);
    s.set_headers(ByteRecord::from_iter(["provided"]));
    s.reset();
    assert!(s.discovers_headers);
    let mut record = ByteRecord::new();
    assert!(matches!(
        s.step_read_byte_record(b"discovered\nvalue\n", true, &mut record).unwrap(),
        Advance::Record
    ));
    assert_eq!(record.get(0), Some(b"value".as_slice()));
    assert_eq!(s.core.header_record().unwrap().get(0), Some(b"discovered".as_slice()));
}

#[test]
fn an_initial_header_override_is_settled_without_consuming_the_first_data_record() {
    let mut s = stream(FormatOptions::CSV, Headers::FirstRecord);
    s.set_headers(ByteRecord::from_iter(["provided"]));
    assert!(s.headers_settled());
    let mut record = ByteRecord::new();
    assert!(matches!(
        s.step_read_byte_record(b"value\n", true, &mut record).unwrap(),
        Advance::Record
    ));
    assert_eq!(record.get(0), Some(b"value".as_slice()));
    assert_eq!(s.core.header_record().unwrap().get(0), Some(b"provided".as_slice()));
}

#[test]
fn header_policies_and_eager_scanning_survive_reset_and_seek() {
    for headers in [
        Headers::None,
        Headers::FirstRecord,
        Headers::Provided(ByteRecord::from_iter(["provided"])),
    ] {
        let discovering = matches!(headers, Headers::FirstRecord);
        for bom in [ReadBom::Detect, ReadBom::Preserve] {
            for (comment, blanks) in [
                (None, BlankRecords::Preserve),
                (Some(b'#'), BlankRecords::Preserve),
                (None, BlankRecords::Skip),
                (Some(b'#'), BlankRecords::Skip),
            ] {
                let mut s = stream(
                    FormatOptions::CSV.read_bom(bom).comment(comment).blank_records(blanks),
                    headers.clone(),
                );
                assert_eq!(s.discovers_headers, discovering);
                assert_eq!(s.headers_resolved, !discovering);
                assert_eq!(s.eager, comment.is_some() || blanks == BlankRecords::Skip);
                s.step_headers(b"header\nvalue\n", true).unwrap();
                s.consumed = 17;
                s.filter_scanned_to = 89;
                s.filter_backoff = 5;
                s.done = true;
                s.cancel(b"");
                s.reset();
                assert_eq!(s.consumed, 0);
                assert_eq!(s.bom_resolved, bom == ReadBom::Preserve);
                assert_eq!(s.discovers_headers, discovering);
                assert_eq!(s.headers_resolved, !discovering);
                assert_eq!((s.filter_scanned_to, s.filter_backoff), (0, 0));
                assert!(!s.is_done());
                assert!(s.failure().is_none());
            }
        }
    }
}

#[test]
fn seek_resets_scan_state_but_preserves_headers_and_first_failure_is_sticky() {
    for bom in [ReadBom::Detect, ReadBom::Preserve] {
        for byte in [0, 12] {
            let mut s = stream(FormatOptions::CSV.read_bom(bom), Headers::FirstRecord);
            s.step_headers(b"old\n", true).unwrap();
            s.set_headers(ByteRecord::from_iter(["provided"]));
            assert!(!s.discovers_headers);
            assert!(s.headers_resolved);
            s.done = true;
            s.filter_scanned_to = 50;
            s.filter_backoff = 9;
            let first = s.fail(Error::new(ErrorKind::RejectedBom, Location::START));
            s.cancel(b"");
            assert_eq!(s.failure().unwrap().kind(), first.kind());
            assert_eq!(s.check_failed().unwrap_err().kind(), ErrorKind::ParserFailed);
            let location = Location {
                byte,
                line: 7,
                record: 3,
                field: 0,
            };
            assert_eq!(s.prepare_seek(location).unwrap(), byte);
            assert_eq!(s.location(b""), location);
            assert_eq!(s.bom_resolved, byte != 0 || bom == ReadBom::Preserve);
            assert!(s.headers_resolved);
            assert!(!s.is_done());
            assert_eq!((s.filter_scanned_to, s.filter_backoff), (0, 0));
            assert_eq!(s.core.header_record().unwrap().get(0), Some(b"provided".as_slice()));
            let invalid = Location { field: 1, ..location };
            let error = s.prepare_seek(invalid).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Configuration);
            assert_eq!(error.to_string(), "CSV seek positions must identify a record boundary with field 0");
            assert_eq!(s.location(b""), location);
        }
    }
}

#[test]
fn partial_bom_and_partial_headers_do_not_advance_the_stream() {
    let mut s = stream(FormatOptions::CSV, Headers::FirstRecord);
    for prefix in [b"".as_slice(), b"\xef", b"\xef\xbb"] {
        assert!(!s.step_headers(prefix, false).unwrap());
        assert!(!s.bom_resolved);
        assert!(!s.headers_resolved);
    }
    assert!(!s.step_headers(b"\xef\xbb\xbfhead", false).unwrap());
    assert!(s.bom_resolved);
    assert!(!s.headers_resolved);
    s.consumed = 23;
    assert!(s.step_headers(b"\xef\xbb\xbfhead\nvalue\n", true).unwrap());
    assert_eq!(s.core.header_record().unwrap().byte_range().start, 26);
    assert!(s.headers_resolved);
}

#[test]
fn nonrecord_steps_do_not_rebase_previously_returned_output() {
    let mut s = stream(FormatOptions::CSV, Headers::None);
    s.consumed = 11;
    let mut bytes = ByteRecord::new();
    assert!(matches!(
        s.step_read_byte_record(b"x\n", true, &mut bytes).unwrap(),
        Advance::Record
    ));
    let before = bytes.byte_range();
    let _ = s.step_read_byte_record(b"x\n", true, &mut bytes).unwrap();
    assert_eq!(bytes.byte_range(), before);

    let mut s = stream(FormatOptions::CSV, Headers::None);
    s.consumed = 11;
    let mut text = TextRecord::new();
    assert!(matches!(s.step_read_text_record(b"x\n", true, &mut text).unwrap(), Advance::Record));
    let before = text.byte_range();
    let _ = s.step_read_text_record(b"x\n", true, &mut text).unwrap();
    assert_eq!(text.byte_range(), before);
}

#[test]
fn literal_scan_guards_watermark_backoff_and_limit_refusals() {
    let literal = Literal::new(b"wanted".to_vec());
    let input = b"one\ntwo\nwanted\n";
    let mut s = stream(FormatOptions::CSV, Headers::FirstRecord);
    s.skip_to_candidate(input, &literal);
    assert_eq!(s.core.byte_offset(), 0);
    assert_eq!(s.filter_scanned_to, 0);
    s.set_headers(ByteRecord::from_iter(["name"]));
    s.cancel(input);
    s.skip_to_candidate(input, &literal);
    assert_eq!(s.core.byte_offset(), 0);
    assert_eq!(s.filter_scanned_to, 0);

    let mut s = stream(FormatOptions::CSV, Headers::None);
    s.consumed = 40;
    s.filter_backoff = 2;
    for remaining in [1, 0] {
        s.skip_to_candidate(input, &literal);
        assert_eq!(s.filter_backoff, remaining);
        assert_eq!(s.core.byte_offset(), 0);
    }
    s.skip_to_candidate(input, &literal);
    assert_eq!(s.core.byte_offset(), 8);
    assert_eq!(s.filter_scanned_to, 48);

    let mut s = stream(FormatOptions::CSV, Headers::None);
    s.skip_to_candidate(b"wanted\n", &literal);
    assert_eq!(s.filter_backoff, FILTER_BACKOFF);
    let mut s = StreamCore::<Dynamic>::new(
        ParseOptions::new()
            .headers(Headers::None)
            .limits(Limits::new(2, 2, 2))
            .into_settings(FormatOptions::CSV)
            .unwrap(),
    );
    s.skip_to_candidate(b"toolong\nwanted\n", &literal);
    assert_eq!(s.core.byte_offset(), 0);
    assert_eq!(s.filter_backoff, FILTER_BACKOFF);

    let mut s = stream(FormatOptions::CSV, Headers::None);
    let newline = Literal::new(b"\n".to_vec());
    s.skip_to_candidate(b"one\ntwo\n", &newline);
    assert_eq!(s.core.byte_offset(), 0, "the literal itself must not be skipped");
    assert_eq!(s.filter_scanned_to, 3);
}

#[test]
fn record_limit_reports_the_inclusive_boundary_and_counts_only_newlines() {
    let mut s = StreamCore::<Dynamic>::new(
        ParseOptions::new()
            .headers(Headers::None)
            .limits(Limits::new(4, 4, 4))
            .into_settings(FormatOptions::CSV)
            .unwrap(),
    );
    s.consumed = 20;
    let error = s.record_limit_error(b"a\n\0x\n\n");
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(error.location().byte, 25);
    assert_eq!(error.location().line, Location::START.line + 2);
    assert_eq!(error.location().record, Location::START.record);
}

#[test]
fn typed_mapping_failures_are_rebased_once_and_latched() {
    let mut s = stream(FormatOptions::CSV, Headers::Provided(ByteRecord::from_iter(["a", "a"])));
    s.consumed = 29;
    let error = s.resolve_optional_typed_mapping(&[], &["a"], &[]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
    assert_eq!(error.location().byte, 29);
    assert_eq!(s.failure().unwrap().kind(), error.kind());
}
