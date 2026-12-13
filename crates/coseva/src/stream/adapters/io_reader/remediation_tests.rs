// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::Cursor;

use super::*;
#[cfg(any(test, feature = "index"))]
use crate::config::ReadBom;
use crate::config::{FieldCount, Headers};
use crate::encoding::{DecodeRecord, FusedFields};
use crate::format::Csv;

#[derive(Debug)]
struct Source {
    bytes: Cursor<Vec<u8>>,
    reads: usize,
    seeks: usize,
    read_mode: ReadMode,
    seek_mode: SeekMode,
    offered_buffers: Option<Vec<Vec<u8>>>,
}

#[derive(Clone, Copy, Debug)]
enum ReadMode {
    Normal,
    InterruptOnce,
    Fail,
    Overreport,
}

#[derive(Clone, Copy, Debug)]
enum SeekMode {
    Normal,
    Fail,
    Wrong,
}

impl Source {
    fn new(input: &[u8]) -> Self {
        Self {
            bytes: Cursor::new(input.to_vec()),
            reads: 0,
            seeks: 0,
            read_mode: ReadMode::Normal,
            seek_mode: SeekMode::Normal,
            offered_buffers: None,
        }
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        if let Some(buffers) = &mut self.offered_buffers {
            buffers.push(buf.to_vec());
        }
        match self.read_mode {
            ReadMode::InterruptOnce => {
                self.read_mode = ReadMode::Normal;
                Err(io::ErrorKind::Interrupted.into())
            }
            ReadMode::Fail => Err(io::Error::other("source stopped")),
            ReadMode::Overreport => Ok(buf.len() + 1),
            ReadMode::Normal => self.bytes.read(buf),
        }
    }
}

impl Seek for Source {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.seeks += 1;
        match self.seek_mode {
            SeekMode::Fail => Err(io::Error::other("seek stopped")),
            SeekMode::Wrong => self.bytes.seek(pos).map(|actual| actual + 1),
            SeekMode::Normal => self.bytes.seek(pos),
        }
    }
}

fn make_reader(input: &[u8]) -> IoReader<Source, Csv> {
    IoReader::new(Source::new(input), ParseOptions::new().headers(Headers::None).buffer_capacity(8)).expect("valid reader settings")
}

#[test]
fn refill_retries_interruption_stops_at_eof_and_compacts_live_suffix() {
    let mut reader = make_reader(b"a\nb\nlast\n");
    reader.input.read_mode = ReadMode::InterruptOnce;
    reader.refill().unwrap();
    assert_eq!(reader.input.reads, 2);
    assert_eq!(reader.filled, 8);
    assert!(reader.next_line().unwrap().is_some());
    reader.stream.core.release_positioned_record();
    reader.compact();
    assert_eq!(&reader.window[..reader.filled], b"b\nlast");
    assert_eq!(reader.stream.consumed, 2);
    assert_eq!(reader.filled, 6);
    reader.refill().unwrap();
    assert_eq!(&reader.window[..reader.filled], b"b\nlast\n");
    assert!(reader.next_line().unwrap().is_some());
    assert!(reader.next_line().unwrap().is_some());
    assert!(reader.next_line().unwrap().is_none());
    let reads = reader.input.reads;
    reader.refill().unwrap();
    assert_eq!(reader.input.reads, reads, "EOF must not touch the source again");
}

#[test]
fn refill_reclaims_outliers_and_grows_window_when_headroom_is_low() {
    let mut reader = make_reader(b"x\n");
    reader.window = vec![0; 256 * 1024];
    let before = reader.window.capacity();
    reader.refill().unwrap();
    assert!(reader.window.capacity() <= before);
    assert!(reader.window.capacity() >= reader.filled);
    assert_eq!(&reader.window[..reader.filled], b"x\n");

    let mut reader = make_reader(b"first_long_record\nsecond\n");
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"first_long_record".as_slice())
    );
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"second".as_slice())
    );
    assert!(reader.next_line().unwrap().is_none());
}

#[test]
fn refill_rejects_overreport_and_absolute_position_overflow_without_committing_bytes() {
    let mut reader = make_reader(b"");
    reader.input.read_mode = ReadMode::Overreport;
    reader.filled = 2;
    let error = reader.refill().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::InvalidData));
    assert_eq!(
        error.clone().into_io_error().unwrap().to_string(),
        "Read implementation returned more bytes than the buffer holds"
    );
    assert_eq!(reader.filled, 2);
    assert_eq!(reader.failure().unwrap().kind(), error.kind());

    let mut reader = make_reader(b"x");
    reader.stream.consumed = usize::MAX;
    let error = reader.refill().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::LocationOverflow);
    assert_eq!(reader.filled, 0);
    assert_eq!(reader.failure().unwrap().kind(), error.kind());
}

#[test]
fn io_errors_propagate_and_latch_on_all_reader_and_header_surfaces() {
    for surface in 0..7 {
        let mut reader = make_reader(b"");
        reader.input.read_mode = ReadMode::Fail;
        if surface >= 3 {
            reader = IoReader::new(Source::new(b""), ParseOptions::new()).unwrap();
            reader.input.read_mode = ReadMode::Fail;
        }
        let error = match surface {
            0 => reader.next_line().unwrap_err(),
            1 => reader.read_byte_record_into(&mut ByteRecord::new()).unwrap_err(),
            2 => reader.read_text_record_into(&mut TextRecord::new()).unwrap_err(),
            3 => reader.headers().unwrap_err(),
            4 => reader.header_index("name").unwrap_err(),
            5 => reader.header_indices("name").unwrap_err(),
            _ => reader.next_matching_line(&Predicate::equals("name", b"x".to_vec())).unwrap_err(),
        };
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::Other));
        assert!(reader.is_done());
        let reads = reader.input.reads;
        assert_eq!(reader.failure().unwrap().kind(), error.kind());
        assert_eq!(reader.headers().unwrap_err().kind(), ErrorKind::ParserFailed);
        assert_eq!(reader.next_line().unwrap_err().kind(), ErrorKind::ParserFailed);
        assert_eq!(
            reader.read_byte_record_into(&mut ByteRecord::new()).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );
        assert_eq!(
            reader.read_text_record_into(&mut TextRecord::new()).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );
        assert_eq!(reader.input.reads, reads);
    }
}

#[test]
fn seek_validation_and_failed_underlying_seeks_do_not_clear_existing_state() {
    let mut reader = make_reader(b"a\nb\n");
    assert!(reader.next_line().unwrap().is_some());
    let previous = reader.location();
    for raw in [false, true] {
        let invalid = Location {
            field: 1,
            ..Location::START
        };
        let error = if raw {
            reader.seek_raw(SeekFrom::Start(0), invalid).unwrap_err()
        } else {
            reader.seek(invalid).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.location(), invalid);
        assert_eq!(reader.location(), previous);
        assert_eq!(reader.input.seeks, 0);
        assert!(reader.failure().is_none());
    }
    reader.input.seek_mode = SeekMode::Fail;
    assert_eq!(
        reader.seek(Location::START).unwrap_err().kind(),
        ErrorKind::Io(io::ErrorKind::Other)
    );
    assert_eq!(reader.location(), previous);
    assert_eq!(reader.failure().unwrap().kind(), ErrorKind::Io(io::ErrorKind::Other));
    assert_eq!(reader.next_line().unwrap_err().kind(), ErrorKind::ParserFailed);
}

#[test]
fn inconsistent_seek_reports_latch_precise_errors_and_rewind_recovers() {
    for operation in 0..3 {
        let mut reader = make_reader(b"a\nb\n");
        assert!(reader.next_line().unwrap().is_some());
        reader.input.seek_mode = SeekMode::Wrong;
        let error = match operation {
            0 => reader.seek(Location::START).unwrap_err(),
            1 => reader.seek_raw(SeekFrom::Start(1), Location::START).unwrap_err(),
            _ => reader.rewind().unwrap_err(),
        };
        assert_eq!(reader.failure().unwrap().kind(), error.kind());
        let expected = match operation {
            0 => "Seek implementation returned an unexpected absolute location",
            1 => "raw seek reached byte 2, but location metadata specified byte 0",
            _ => "Seek implementation did not rewind to byte zero",
        };
        assert_eq!(error.into_io_error().unwrap().to_string(), expected);
        reader.input.seek_mode = SeekMode::Normal;
        reader.rewind().unwrap();
        assert!(reader.failure().is_none());
        assert!(!reader.eof);
        assert_eq!(reader.filled, 0);
        assert_eq!(reader.next_line().unwrap().unwrap().record().unwrap().get(0), Some(b"a".as_slice()));
    }
}

#[test]
fn rewind_rediscovers_changed_headers_and_restart_replays_header_failures() {
    let mut reader = IoReader::<_, Csv>::new(Source::new(b"old\nrow\n"), ParseOptions::new()).unwrap();
    assert_eq!(reader.header_index("old").unwrap(), Some(0));
    while reader.next_line().unwrap().is_some() {}
    reader.input.bytes.get_mut()[..3].copy_from_slice(b"new");
    reader.rewind().unwrap();
    assert!(!reader.stream.headers_resolved);
    assert_eq!(reader.header_index("new").unwrap(), Some(0));
    assert_eq!(reader.header_index("old").unwrap(), None);
    reader.input.bytes.get_mut()[..4].copy_from_slice(b"ba\"d");
    reader.seek(Location::START).unwrap_err();
    assert!(reader.failure().is_some());
}

#[test]
fn seek_preparation_propagates_unsettled_header_and_width_failures() {
    for input in [b"ba\"d\nrow\n".as_slice(), b"\"unfinished"] {
        let mut reader = IoReader::<_, Csv>::new(Source::new(input), ParseOptions::new().field_count(FieldCount::MatchFirst)).unwrap();
        let first = reader.headers().unwrap_err();
        assert_eq!(reader.failure().unwrap().kind(), first.kind());
        assert_eq!(
            reader.seek_raw(SeekFrom::Start(0), Location::START).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );
        assert_eq!(reader.input.seeks, 0);
    }
    for raw in [false, true] {
        let mut reader = IoReader::<_, Csv>::new(
            Source::new(b"a,b\n\"unterminated"),
            ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
        )
        .unwrap();
        reader.input.read_mode = ReadMode::Fail;
        let error = if raw {
            reader.seek_raw(SeekFrom::Start(0), Location::START).unwrap_err()
        } else {
            reader.seek(Location::START).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::Other));
        assert_eq!(reader.input.seeks, 0);
    }
}

#[cfg(any(test, feature = "index"))]
#[test]
fn bound_seek_reuses_the_window_and_resets_filter_and_eof_state() {
    for bom in [ReadBom::Detect, ReadBom::Preserve] {
        let mut reader = IoReader::<_, Dynamic>::with_options(
            Source::new(b"a\nb\nc\n"),
            FormatOptions::CSV.read_bom(bom),
            ParseOptions::new().headers(Headers::None).buffer_capacity(8),
        )
        .unwrap();
        assert!(reader.next_line().unwrap().is_some());
        reader.stream.done = true;
        reader.stream.filter_scanned_to = 19;
        reader.stream.filter_backoff = 3;
        let location = Location {
            byte: 2,
            line: 2,
            record: 1,
            field: 0,
        };
        reader.seek_bound(location).unwrap();
        assert_eq!(reader.input.seeks, 0);
        assert!(!reader.stream.done);
        assert_eq!((reader.stream.filter_scanned_to, reader.stream.filter_backoff), (0, 0));
        assert_eq!(reader.next_line().unwrap().unwrap().record().unwrap().get(0), Some(b"b".as_slice()));
        reader.seek_bound(Location { field: 1, ..location }).unwrap_err();
        reader.eof = true;
        reader.set_start_location(location);
        assert_eq!(reader.filled, 0);
        assert!(!reader.eof);
    }
}

#[test]
fn typed_decode_failures_rebase_and_replay_through_the_adapter() {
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
    let mut reader = make_reader(b"value\n");
    let mapping = reader.resolve_optional_typed_mapping(&["name"], &[]).unwrap();
    assert!(reader.advance().unwrap());
    reader.stream.consumed = 31;
    let error = reader.decode_with_mapping(&mapping, Reject).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Encode);
    assert_eq!(error.location().byte, 31);
    assert_eq!(reader.failure().unwrap().kind(), error.kind());
    assert_eq!(
        reader.decode_with_mapping(&mapping, Reject).unwrap_err().kind(),
        ErrorKind::ParserFailed
    );
}

#[test]
fn path_construction_rejects_invalid_configuration_before_opening() {
    let missing = "crates/coseva/src/stream/__missing__/input.csv";
    assert_eq!(
        IoReader::<File, Csv>::new_path(missing, ParseOptions::new().buffer_capacity(0))
            .unwrap_err()
            .kind(),
        ErrorKind::Configuration
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn path_construction_returns_open_errors() {
    let dir = tempfile::TempDir::new().unwrap();
    let missing = dir.path().join("__missing__").join("input.csv");
    assert_eq!(
        IoReader::<File, Csv>::new_path(missing, ParseOptions::new()).unwrap_err().kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
}

#[cfg(any(test, feature = "index"))]
#[test]
fn bound_seek_falls_back_to_recover_failure_and_revisit_discarded_or_bom_bytes() {
    for case in 0..3 {
        let mut reader = make_reader(b"a\nb\nc\n");
        assert!(reader.next_line().unwrap().is_some());
        match case {
            0 => {
                reader.stream.fail(Error::new(ErrorKind::RejectedBom, Location::START));
            }

            1 => {
                reader.stream.core.release_positioned_record();
                reader.compact();
                assert_eq!(reader.stream.consumed, 2);
            }
            _ => {}
        }
        let location = if case == 0 {
            Location {
                byte: 2,
                line: 2,
                record: 1,
                field: 0,
            }
        } else {
            Location::START
        };
        reader.seek_bound(location).unwrap();
        assert_eq!(reader.input.seeks, 1);
        assert!(reader.failure().is_none());
        let expected = if case == 0 { b"b" } else { b"a" };
        assert_eq!(
            reader.next_line().unwrap().unwrap().record().unwrap().get(0),
            Some(expected.as_slice())
        );
    }
}

#[test]
fn advancing_past_a_full_window_releases_the_old_record_before_refilling() {
    let mut reader = make_reader(b"first\nsecond\nthird\n");
    for (expected, consumed) in [(b"first".as_slice(), 0), (b"second", 6), (b"third", 13)] {
        assert_eq!(reader.next_line().unwrap().unwrap().record().unwrap().get(0), Some(expected));
        assert_eq!(reader.stream.consumed, consumed);
        assert_eq!(reader.window.len(), 8, "old records must not grow the window");
    }
    assert!(reader.next_line().unwrap().is_none());
}

#[test]
fn named_filters_use_owned_headers_and_duplicate_names_do_not_poison_the_reader() {
    let mut reader = make_reader(b"match\n");
    reader.set_headers(ByteRecord::from_iter(["name"]));
    assert_eq!(
        reader
            .next_matching_line(&Predicate::equals("name", b"match".to_vec()))
            .unwrap()
            .unwrap()
            .record()
            .unwrap()
            .get(0),
        Some(b"match".as_slice())
    );

    let mut reader = IoReader::<_, Csv>::new(Source::new(b"name,name\nleft,right\n"), ParseOptions::new()).unwrap();
    let error = reader
        .next_matching_line(&Predicate::equals("name", b"right".to_vec()))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
    assert!(reader.failure().is_none());
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(1),
        Some(b"right".as_slice())
    );
}

#[test]
fn cor14_typed_mapping_error_after_multiline_header_reports_physical_line() {
    let mut reader = IoReader::<_, Csv>::new(Source::new(b"\"h1\nstill_h1\",h2\nv1,v2\n"), ParseOptions::new()).unwrap();
    let error = reader.resolve_optional_typed_mapping(&["missing"], &[]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::MissingHeader);
    assert_eq!(error.location().line, 3);
}

#[test]
fn literal_filter_skips_proven_nonmatching_records_in_the_actual_window() {
    let mut reader = IoReader::<_, Csv>::new(
        Source::new(b"absent\nabsent\nwanted\n"),
        ParseOptions::new().headers(Headers::None).buffer_capacity(64),
    )
    .unwrap();
    assert_eq!(
        reader
            .next_matching_line(&Predicate::equals(0, b"wanted".to_vec()))
            .unwrap()
            .unwrap()
            .record()
            .unwrap()
            .get(0),
        Some(b"wanted".as_slice())
    );
    assert_eq!(reader.stream.filter_scanned_to, 14);
    assert_eq!(reader.input.reads, 1);
}

#[test]
fn outlier_refill_releases_real_unescape_scratch_and_initializes_new_read_space() {
    let field = "x".repeat(100_000);
    let input = format!("\"{field}\"\"\"\nsmall\nlast\n");
    let mut reader = IoReader::<_, Csv>::new(
        Source::new(input.as_bytes()),
        ParseOptions::new().headers(Headers::None).buffer_capacity(1024),
    )
    .unwrap();
    let expected = format!("{field}\"");
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(expected.as_bytes())
    );
    assert!(reader.stream.core.scratch_capacity_for_testing() >= 100_000);
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"small".as_slice())
    );
    let window_before = reader.window.capacity();
    let scratch_before = reader.stream.core.scratch_capacity_for_testing();
    reader.refill().unwrap();
    assert!(reader.window.capacity() <= window_before);
    assert!(reader.window.capacity() >= reader.filled);
    assert!(reader.stream.core.scratch_capacity_for_testing() <= scratch_before);

    let mut reader = make_reader(b"123456789\n");
    reader.refill().unwrap();
    reader.input.offered_buffers = Some(Vec::new());
    reader.refill().unwrap();
    assert_eq!(reader.input.offered_buffers.as_ref().unwrap(), &[vec![0; 8]]);
}

#[cfg(any(test, feature = "index"))]
#[test]
fn bound_seek_settles_real_header_bom_and_width_discovery_before_window_reuse() {
    for (input, options) in [
        (b"name\nrow\n".as_slice(), ParseOptions::new()),
        (b"\xef\xbb\xbfrow\n", ParseOptions::new().headers(Headers::None)),
        (
            b"a,b\nc,d\n",
            ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
        ),
    ] {
        let mut reader = IoReader::<_, Csv>::new(Source::new(input), options).unwrap();
        reader.refill().unwrap();
        if input == b"name\nrow\n" || input == b"a,b\nc,d\n" {
            assert!(reader.stream.resolve_bom(&reader.window[..reader.filled], false).unwrap());
        }
        let location = if input.starts_with(b"\xef") {
            Location {
                byte: 3,
                ..Location::START
            }
        } else {
            Location {
                byte: if input == b"a,b\nc,d\n" { 4 } else { 5 },
                line: 2,
                record: 1,
                field: 0,
            }
        };
        reader.seek_bound(location).unwrap();
        assert_eq!(reader.input.seeks, 1);
        assert!(reader.stream.headers_resolved);
        assert!(!reader.stream.core.needs_first_record_width());
    }
}

#[cfg(any(test, feature = "index"))]
#[test]
fn bound_seek_reuses_the_exact_start_of_a_preserved_or_compacted_window() {
    for compact in [false, true] {
        let mut reader = IoReader::<_, Dynamic>::with_options(
            Source::new(b"first\nsecond\n"),
            FormatOptions::CSV.read_bom(ReadBom::Preserve),
            ParseOptions::new().headers(Headers::None).buffer_capacity(8),
        )
        .unwrap();
        let location = if compact {
            reader.next_line().unwrap().unwrap();
            reader.next_line().unwrap().unwrap();
            assert_eq!(reader.stream.consumed, 6);
            Location {
                byte: 6,
                line: 2,
                record: 1,
                field: 0,
            }
        } else {
            reader.refill().unwrap();
            Location::START
        };
        reader.seek_bound(location).unwrap();
        assert_eq!(reader.input.seeks, 0);
        assert_eq!(
            reader.next_line().unwrap().unwrap().record().unwrap().get(0),
            Some(if compact { b"second".as_slice() } else { b"first" })
        );
    }
}

#[test]
fn rewind_releases_discovered_headers_before_the_next_discovery() {
    let mut reader = IoReader::<_, Csv>::new(Source::new(b"original\nrow\n"), ParseOptions::new()).unwrap();
    assert_eq!(reader.header_index("original").unwrap(), Some(0));
    reader.rewind().unwrap();
    assert!(reader.stream.core.header_record().is_none());
    assert!(!reader.stream.headers_resolved);
    assert_eq!(reader.header_index("original").unwrap(), Some(0));
}

#[test]
fn failed_seek_preparation_requires_both_headers_and_first_width_to_be_settled() {
    for (input, options) in [
        (b"ba\"d\n".as_slice(), ParseOptions::new()),
        (
            b"\"unfinished",
            ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
        ),
    ] {
        let mut reader = IoReader::<_, Csv>::new(Source::new(input), options).unwrap();
        let first = reader.read_byte_record_into(&mut ByteRecord::new()).unwrap_err();
        let error = reader.seek(Location::START).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ParserFailed);
        assert_eq!(error.location(), first.location());
        assert_eq!(reader.input.seeks, 0);
    }
}

#[test]
fn seek_preparation_propagates_first_record_scan_and_materialization_errors() {
    for input in [b"\"unfinished".as_slice(), b"ba\"d\n"] {
        let mut reader = IoReader::<_, Csv>::new(
            Source::new(input),
            ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
        )
        .unwrap();
        let error = reader.seek(Location::START).unwrap_err();
        assert_eq!(
            error.kind(),
            if input[0] == b'"' {
                ErrorKind::UnterminatedQuotedField
            } else {
                ErrorKind::UnexpectedQuote
            }
        );
        assert_eq!(reader.failure().unwrap().kind(), error.kind());
        assert_eq!(reader.input.seeks, 0);
    }
}

#[test]
fn seek_preparation_accepts_a_record_ending_at_the_last_initialized_byte() {
    let mut reader = IoReader::<_, Csv>::new(
        Source::new(b"1234567\n"),
        ParseOptions::new()
            .headers(Headers::None)
            .field_count(FieldCount::MatchFirst)
            .buffer_capacity(8),
    )
    .unwrap();
    reader.seek(Location::START).unwrap();
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"1234567".as_slice())
    );
}

#[test]
fn seeking_without_header_replay_defers_reads_and_io_errors() {
    for location in [
        Location::START,
        Location {
            byte: 6,
            line: 2,
            record: 1,
            field: 0,
        },
    ] {
        let mut reader = make_reader(b"first\nsecond\n");
        reader.next_line().unwrap().unwrap();
        reader.input.read_mode = ReadMode::Fail;
        let reads = reader.input.reads;
        reader.seek(location).unwrap();
        assert_eq!(reader.input.reads, reads);
        let error = reader.next_line().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::Other));
        assert_eq!(error.into_io_error().unwrap().to_string(), "source stopped");
    }
}

#[test]
fn first_width_seek_propagates_an_io_error_after_bom_and_header_resolution() {
    let mut reader = IoReader::<_, Csv>::new(
        Source::new(b"first record is longer than the initial window\n"),
        ParseOptions::new()
            .headers(Headers::None)
            .field_count(FieldCount::MatchFirst)
            .buffer_capacity(4),
    )
    .unwrap();
    reader.ensure_headers().unwrap();
    assert_eq!(reader.filled, 0);
    reader.input.read_mode = ReadMode::Fail;
    let error = reader.seek(Location::START).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::Other));
    assert_eq!(error.into_io_error().unwrap().to_string(), "source stopped");
    assert_eq!(reader.input.seeks, 0);
}

#[cfg(any(test, feature = "index"))]
#[test]
fn bound_seek_to_preserved_bom_start_rediscovers_headers_instead_of_returning_them_as_data() {
    let mut reader = IoReader::<_, Dynamic>::with_options(
        Source::new(b"name\nrow\n"),
        FormatOptions::CSV.read_bom(ReadBom::Preserve),
        ParseOptions::new(),
    )
    .unwrap();
    assert_eq!(reader.header_index("name").unwrap(), Some(0));
    reader.seek_bound(Location::START).unwrap();
    assert_eq!(reader.input.seeks, 1);
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"row".as_slice())
    );
}

#[test]
fn a_one_byte_record_is_reclaimed_before_the_next_read() {
    let mut reader = make_reader(b"\nsecond\nthird\n");
    reader.next_line().unwrap().unwrap();
    reader.stream.core.release_positioned_record();
    reader.compact();
    assert_eq!(reader.stream.consumed, 1);
    assert_eq!(&reader.window[..reader.filled], b"second\n");
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"second".as_slice())
    );
}

#[test]
fn rewinding_an_initially_empty_source_discovers_headers_appended_later() {
    let mut reader = IoReader::<_, Csv>::new(Source::new(b""), ParseOptions::new()).unwrap();
    assert!(reader.headers().unwrap().is_none());
    reader.input.bytes.get_mut().extend_from_slice(b"name\nvalue\n");
    reader.rewind().unwrap();
    assert_eq!(reader.header_index("name").unwrap(), Some(0));
    assert_eq!(
        reader.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"value".as_slice())
    );
}
