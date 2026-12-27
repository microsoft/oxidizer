// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::cell::Cell;

use super::*;
use crate::config::{Headers, Limits, ReadBom};
use crate::format::Csv;

#[derive(Clone, Copy, Debug)]
enum RecordSurface {
    Line,
    ByteRecord,
    TextRecord,
    MatchingLine,
}

const ALL_SURFACES: [RecordSurface; 4] = [
    RecordSurface::Line,
    RecordSurface::ByteRecord,
    RecordSurface::TextRecord,
    RecordSurface::MatchingLine,
];

const UNFILTERED_SURFACES: [RecordSurface; 3] = [RecordSurface::Line, RecordSurface::ByteRecord, RecordSurface::TextRecord];
fn make_reader() -> ByteReader<Csv> {
    ByteReader::new(ParseOptions::new().headers(Headers::None)).expect("valid reader settings")
}

#[test]
#[should_panic(expected = "session already taken")]
fn taken_session_rejects_read_access() {
    Session::<Csv>::Taken.get();
}

#[test]
#[should_panic(expected = "session already taken")]
fn taken_session_rejects_write_access() {
    Session::<Csv>::Taken.get_mut();
}

#[test]
fn a_transferred_owned_session_does_not_return_another_reader() {
    let mut items = make_reader().finish().unwrap();
    assert!(items.next_line().unwrap().is_none());
    drop(mem::replace(&mut items.session, Session::Taken));
    assert!(items.into_reset_reader().is_none());
}

#[test]
#[should_panic(expected = "borrowed direct steps return Record or NeedMore before EOF")]
fn borrowed_direct_steps_reject_done_before_eof() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.read_bom(ReadBom::Preserve),
        ParseOptions::new().headers(Headers::None),
    )
    .unwrap();
    let mut items = reader.push(b"value\n").unwrap();
    assert!(items.direct_text);
    items
        .read_borrowed_text_record_with(
            &mut TextRecord::new(),
            |_, _, _, _| Ok(Advance::Done),
            |_, _, _, _| Ok(Advance::NeedMore),
        )
        .unwrap();
}

#[test]
#[should_panic(expected = "window steps return Record, Done, or an error at EOF")]
fn window_steps_reject_need_more_at_eof() {
    let mut items = make_reader().finish().unwrap();
    items
        .drive_absorbing(
            &mut (),
            |_, ()| Ok(false),
            |_, _, at_eof, ()| {
                assert!(at_eof);
                Ok(Advance::NeedMore)
            },
        )
        .unwrap();
}

#[test]
#[should_panic(expected = "header discovery completes or returns an error at EOF")]
fn header_steps_reject_incomplete_discovery_at_eof() {
    let mut items = make_reader().finish().unwrap();
    items
        .drive_headers(|_, _, at_eof| {
            assert!(at_eof);
            Ok(false)
        })
        .unwrap();
}

#[test]
fn borrowed_settlement_retains_exact_limit_windows_and_latches_only_oversized_tails() {
    for extra in [0, 1, 2] {
        let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 64, 4))).unwrap();
        let bound = reader.stream.window_bound();
        let tail = vec![b'x'; bound - 1 + extra];
        let input = [b"a\n".to_vec(), tail.clone()].concat();
        let mut items = reader.push(&input).unwrap();
        assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().get(0), Some(b"a".as_slice()));
        assert!(items.borrowed);
        let result = items.complete_operation();
        let kept = &tail[..tail.len().min(bound)];
        assert_eq!(items.session.get().window, kept);
        assert_eq!(items.session.get().stream.consumed, 2);
        assert!(items.done);
        assert!(!items.session.get().active);
        if tail.len() > bound {
            let error = result.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
            assert_eq!(items.failure().unwrap().location(), error.location());
            items.complete_operation().unwrap();
            assert_eq!(items.session.get().window, kept);
        } else {
            result.unwrap();
            assert!(items.failure().is_none());
            assert_eq!(items.absorbed, input.len());
            assert!(!items.borrowed);
        }
    }
}

#[test]
fn ignored_prefix_compaction_keeps_the_comment_checkpoint_and_absolute_line_origin() {
    let format = FormatOptions::CSV.comment(Some(b'#'));
    let mut reader = ByteReader::with_options(format, ParseOptions::new().headers(Headers::None)).unwrap();
    let prefix = b"#first\n#second\n#unfinished";
    reader.window.extend_from_slice(prefix);
    reader.need_more_len = NonZeroUsize::new(prefix.len());
    let mut items = reader.push(b" continuation\nvalue\n").unwrap();
    let ignored = {
        let reader = items.session.get_mut();
        reader
            .stream
            .core
            .advance_window::<crate::format::Dynamic>(&reader.window, false)
            .unwrap();
        reader.stream.core.ignored_prefix().unwrap()
    };
    assert!(ignored > 0 && ignored <= prefix.len());
    items.compact_ignored_prefix();
    assert_eq!(items.session.get().window, &prefix[ignored..]);
    assert_eq!(items.session.get().need_more_len, None);
    assert_eq!(items.session.get().stream.consumed, ignored);
    assert_eq!(items.session.get().stream.core.ignored_prefix(), Some(0));
    items.compact_ignored_prefix();
    {
        let mut line = items.next_line().unwrap().unwrap();
        let record = line.record().unwrap();
        assert_eq!(record.get(0), Some(b"value".as_slice()));
        assert_eq!(record.byte_range().start, prefix.len() + b" continuation\n".len());
    }
    let location = items.location();
    assert_eq!((location.byte, location.line), (prefix.len() + b" continuation\nvalue\n".len(), 5));
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn absorbing_handoff_completion_propagates_a_caller_view_expansion() {
    struct ExpandableView<'a> {
        initial: &'a [u8],
        expanded: &'a [u8],
        expand: &'a Cell<bool>,
    }
    impl AsRef<[u8]> for ExpandableView<'_> {
        fn as_ref(&self) -> &[u8] {
            if self.expand.get() { self.expanded } else { self.initial }
        }
    }
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 64, 8))).unwrap();
    let bound = reader.stream.window_bound();
    {
        let mut opening = reader.push(b"a").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    let expanded = b"\nxy01234567890123456789";
    let expand = Cell::new(false);
    let mut items = reader
        .push(ExpandableView {
            initial: b"\nxy",
            expanded,
            expand: &expand,
        })
        .unwrap();
    assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().get(0), Some(b"a".as_slice()));
    assert!(!items.borrowed);
    let outcome = items.advance_absorbing();
    assert!(matches!(&outcome, Ok(false)));
    assert!(items.borrowed);
    assert_eq!(items.session.get().stream.consumed, b"a\n".len());
    // The caller expands its view at the real advance/completion boundary.
    expand.set(true);
    let error = items.line_after_advance(outcome).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(error.location().byte, b"a\n".len() + 5);
    assert_eq!(error.location().line, 2);
    assert_eq!(items.session.get().window, expanded[1..=bound]);
    assert!(items.borrowed);
    assert!(items.done);
    assert!(!items.session.get().active);
    assert_eq!(items.failure().unwrap().location(), error.location());
    assert_eq!(items.next_line().unwrap_err().kind(), ErrorKind::ParserFailed);
}

#[test]
fn absorbing_finish_reclaims_actual_scratch_after_seek_recovery() {
    let repetitions = 32 * 1024;
    let mut input = vec![b'"'];
    for _ in 0..repetitions {
        input.extend_from_slice(b"a\"\"");
    }
    input.extend_from_slice(b"\"\nsmall\n");
    let mut reader = ByteReader::<Csv>::new(
        ParseOptions::new()
            .headers(Headers::None)
            .limits(Limits::new(512 * 1024, 256 * 1024, 8)),
    )
    .unwrap();
    let mut items = reader.push(input.as_slice()).unwrap();
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0).unwrap().len(),
        repetitions * 2
    );
    let grown = items.session.get().stream.core.scratch_capacity_for_testing();
    assert!(grown >= repetitions * 2);
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"small".as_slice())
    );
    assert_eq!(items.session.get().stream.core.scratch_capacity_for_testing(), grown);
    let boundary = items.location();
    assert_eq!(boundary.byte, input.len());
    assert_eq!(boundary.field, 0);
    drop(items);
    assert_eq!(reader.failure().unwrap().kind(), ErrorKind::Cancelled);
    assert_eq!(reader.seek_to(boundary).unwrap(), input.len());
    assert_eq!(reader.stream.core.scratch_capacity_for_testing(), grown);
    let mut ending = reader.finish().unwrap();
    assert!(!ending.borrowed);
    assert!(ending.next_line().unwrap().is_none());
    assert!(!ending.borrowed);
    assert_eq!(ending.session.get().stream.core.scratch_capacity_for_testing(), 8 * 1024);
    assert_eq!(ending.location(), boundary);
    assert!(ending.next_line().unwrap().is_none());
}

#[test]
fn abandoned_and_forgotten_operations_cancel_every_entry_point() {
    for next in 0..3 {
        let mut reader = make_reader();
        let mut items = reader.push(b"first\nsecond\n").unwrap();
        assert!(items.next_line().unwrap().is_some());
        let location = items.location();
        drop(items);
        assert!(!reader.active);
        assert_eq!(
            reader.stream.core.window_anchor(),
            reader.stream.core.byte_offset(),
            "cancellation releases the positioned record"
        );
        assert_eq!(reader.failure().unwrap().kind(), ErrorKind::Cancelled);
        assert_eq!(reader.failure().unwrap().location(), location);
        match next {
            0 => assert_eq!(reader.push(b"third\n").unwrap_err().kind(), ErrorKind::Cancelled),
            1 => assert_eq!(reader.finish().unwrap_err().kind(), ErrorKind::Cancelled),
            _ => {
                reader.reset();
                let items = reader.push(b"first\n").unwrap();
                mem::forget(items);
                assert!(reader.active);
                assert_eq!(reader.seek_to(Location::START).unwrap_err().kind(), ErrorKind::Cancelled);
            }
        }
    }
    for finish in [false, true] {
        let mut reader = make_reader();
        mem::forget(reader.push(b"").unwrap());
        let error = if finish {
            reader.finish().unwrap_err()
        } else {
            reader.push(b"").unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::Cancelled);
    }
}

#[test]
fn completed_operations_are_fused_without_reactivating_or_absorbing_again() {
    let mut reader = make_reader();
    {
        let mut items = reader.push(b"complete\npartial").unwrap();
        assert_eq!(items.stride, 0);
        assert!(!items.session.get().finished);
        assert!(items.next_line().unwrap().is_some());
        assert!(items.next_line().unwrap().is_none());
        let consumed = items.session.get().stream.consumed;
        assert!(items.done);
        assert!(!items.borrowed);
        assert!(!items.session.get().active);
        assert_eq!(items.absorbed, b"complete\npartial".len());
        assert_eq!(items.session.get().window, b"partial");
        assert_eq!(items.session.get().need_more_len, NonZeroUsize::new(7));
        assert!(items.next_line().unwrap().is_none());
        assert!(!items.read_byte_record_into(&mut ByteRecord::new()).unwrap());
        assert!(!items.read_text_record_into(&mut TextRecord::new()).unwrap());
        assert!(
            items
                .next_matching_line(&Predicate::equals(0, b"partial".to_vec()))
                .unwrap()
                .is_none()
        );
        assert_eq!(items.session.get().stream.consumed, consumed);
        assert_eq!(items.session.get().window, b"partial");
        assert!(items.into_reset_reader().is_none());
    }
    assert!(!reader.active);
    let mut tail = reader.finish().unwrap();
    assert_eq!(tail.stride, 0);
    assert!(tail.session.get().active);
    assert!(tail.session.get().finished);
    assert!(!tail.direct_text);
    assert_eq!(
        tail.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"partial".as_slice())
    );
    assert!(tail.next_line().unwrap().is_none());
    assert_eq!(tail.session.get().window, b"");
    assert_eq!(tail.session.get().stream.consumed, b"complete\npartial".len());
    let reset = tail.into_reset_reader().unwrap();
    assert!(!reset.active);
    assert!(!reset.finished);
    assert_eq!(reset.need_more_len, None);
    assert_eq!(reset.window, b"");
}

#[test]
fn incomplete_finish_cannot_be_recovered_and_seek_clears_boundary_cache() {
    let mut reader = make_reader();
    let mut items = reader.push(b"partial").unwrap();
    assert!(items.next_line().unwrap().is_none());
    drop(items);
    assert_eq!(reader.window, b"partial");
    assert_eq!(reader.need_more_len, NonZeroUsize::new(7));
    let mut items = reader.push(b"-more").unwrap();
    assert!(items.next_line().unwrap().is_none());
    drop(items);
    assert_eq!(reader.window, b"partial-more");
    assert_eq!(reader.need_more_len, NonZeroUsize::new(12));
    reader.finished = true;
    let location = Location {
        byte: 19,
        line: 4,
        record: 3,
        field: 0,
    };
    assert_eq!(reader.seek_to(location).unwrap(), 19);
    assert_eq!(reader.window, b"");
    assert_eq!(reader.need_more_len, None);
    assert!(!reader.finished);
    assert_eq!(reader.location(), location);
    let mut items = reader.push(b"x\n").unwrap();
    assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().byte_range().start, 19);
    assert!(items.next_line().unwrap().is_none());
    drop(items);
    assert!(reader.finish().unwrap().into_reset_reader().is_none());
}

#[test]
fn absorption_distinguishes_boundaries_interiors_and_geometric_rescans() {
    let mut reader = make_reader();
    reader.window.extend_from_slice(b"old");
    let mut items = reader.push(b"ab\ncdef").unwrap();
    assert!(!items.borrowed);
    assert!(matches!(items.absorb().unwrap(), Absorbed::Boundary));
    assert_eq!(items.absorbed, 4);
    assert_eq!(items.stride, ABSORB_STRIDE);
    assert_eq!(items.session.get().window, b"oldab\nc");
    assert!(matches!(items.absorb().unwrap(), Absorbed::Boundary));
    assert_eq!(items.stride, ABSORB_STRIDE * 2);
    assert_eq!(items.session.get().window, b"oldab\ncdef");
    assert!(matches!(items.absorb().unwrap(), Absorbed::Drained));
    items.done = true;

    let mut reader = make_reader();
    reader.window.extend_from_slice(b"old");
    let mut items = reader.push(b"interior").unwrap();
    assert!(matches!(items.absorb().unwrap(), Absorbed::Interior));
    assert_eq!(items.absorbed, 8);
    assert_eq!(items.stride, ABSORB_STRIDE);
    items.done = true;
}

#[test]
fn bounded_absorption_retains_the_failing_window_and_error() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None).limits(Limits::new(4, 64, 4))).unwrap();
    reader.window.extend_from_slice(b"abcdef");
    let bound = reader.stream.window_bound();
    reader.window.resize(bound, b'x');
    let expected = reader.window.clone();
    let mut items = reader.push(b"more").unwrap();
    let error = items.absorb().err().expect("bounded window");
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(items.session.get().window, expected);
    assert_eq!(items.failure().unwrap().kind(), error.kind());
    items.finish_failed();
    assert!(items.done);
    assert!(!items.session.get().active);
}

#[test]
fn split_records_return_to_zero_copy_and_rebase_each_output_surface() {
    for surface in UNFILTERED_SURFACES {
        let mut reader = make_reader();
        let mut opening = reader.push(b"fir").unwrap();
        assert!(opening.next_line().unwrap().is_none());
        drop(opening);
        let mut items = reader.push(b"st\nsecond\nthird\n").unwrap();
        assert!(!items.borrowed);
        let mut bytes = ByteRecord::new();
        let mut text = TextRecord::new();
        for (expected, offset) in [(b"first".as_slice(), 0), (b"second".as_slice(), 6), (b"third".as_slice(), 13)] {
            let actual = match surface {
                RecordSurface::Line => {
                    let mut line = items.next_line().unwrap().unwrap();
                    let record = line.record().unwrap();
                    assert_eq!(record.byte_range().start, offset);
                    record.get(0).unwrap().to_vec()
                }
                RecordSurface::ByteRecord => {
                    assert!(items.read_byte_record_into(&mut bytes).unwrap());
                    assert_eq!(bytes.byte_range().start, offset);
                    bytes.get(0).unwrap().to_vec()
                }
                RecordSurface::TextRecord => {
                    assert!(items.read_text_record_into(&mut text).unwrap());
                    assert_eq!(text.byte_range().start, offset);
                    text.get(0).unwrap().as_bytes().to_vec()
                }
                RecordSurface::MatchingLine => unreachable!("UNFILTERED_SURFACES omits MatchingLine"),
            };
            assert_eq!(actual, expected);
        }
        assert!(items.borrowed);
        assert_eq!(items.session.get().window, b"");
        assert_eq!(items.session.get().need_more_len, None);
        assert!(items.direct_text);
        assert!(items.next_line().unwrap().is_none());
    }
}

#[test]
fn latched_errors_replay_on_every_drain_surface_without_cancellation_overwrite() {
    for absorbing in [false, true] {
        for surface in ALL_SURFACES {
            let mut reader = ByteReader::<Dynamic>::with_options(
                FormatOptions::CSV.read_bom(ReadBom::Reject),
                ParseOptions::new().headers(Headers::None),
            )
            .unwrap();
            if absorbing {
                let mut prefix = reader.push(b"\xef").unwrap();
                assert!(prefix.next_line().unwrap().is_none());
            }
            let input = if absorbing {
                b"\xbb\xbfrow\n".as_slice()
            } else {
                b"\xef\xbb\xbfrow\n".as_slice()
            };
            let mut items = reader.push(input).unwrap();
            let error = match surface {
                RecordSurface::Line => items.next_line().unwrap_err(),
                RecordSurface::ByteRecord => items.read_byte_record_into(&mut ByteRecord::new()).unwrap_err(),
                RecordSurface::TextRecord => items.read_text_record_into(&mut TextRecord::new()).unwrap_err(),
                RecordSurface::MatchingLine => items.next_matching_line(&Predicate::equals(0, b"row".to_vec())).unwrap_err(),
            };
            assert_eq!(error.kind(), ErrorKind::RejectedBom);
            assert!(items.done);
            assert!(!items.session.get().active);
            assert_eq!(items.failure().unwrap().kind(), error.kind());
            assert_eq!(items.next_line().unwrap_err().kind(), ErrorKind::ParserFailed);
            assert_eq!(
                items.read_byte_record_into(&mut ByteRecord::new()).unwrap_err().kind(),
                ErrorKind::ParserFailed
            );
            assert_eq!(
                items.read_text_record_into(&mut TextRecord::new()).unwrap_err().kind(),
                ErrorKind::ParserFailed
            );
            assert_eq!(
                items.next_matching_line(&Predicate::equals(0, b"row".to_vec())).unwrap_err().kind(),
                ErrorKind::ParserFailed
            );
            drop(items);
            assert_eq!(reader.failure().unwrap().kind(), error.kind());
        }
    }
}

#[test]
fn named_filters_distinguish_recoverable_duplicates_from_fatal_header_syntax() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
    assert!(reader.headers().is_none());
    assert_eq!(reader.header_indices("a"), &[] as &[usize]);
    let mut items = reader.push(b"a,a\nx,y\n").unwrap();
    assert_eq!(
        items.next_matching_line(&Predicate::equals("a", b"x".to_vec())).unwrap_err().kind(),
        ErrorKind::DuplicateHeader
    );
    assert!(items.failure().is_none());
    assert!(!items.done);
    assert_eq!(items.header_indices("a"), &[0, 1]);
    assert!(items.next_line().unwrap().is_some());
    assert!(items.next_line().unwrap().is_none());

    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
    let mut items = reader.push(b"ba\"d\nrow\n").unwrap();
    let error = items.next_matching_line(&Predicate::equals("name", b"row".to_vec())).unwrap_err();
    assert_ne!(error.kind(), ErrorKind::DuplicateHeader);
    assert_eq!(items.failure().unwrap().kind(), error.kind());
    assert!(items.done);
}

#[test]
fn ignored_comment_prefixes_are_compacted_before_more_bytes_are_absorbed() {
    let mut reader =
        ByteReader::<Dynamic>::with_options(FormatOptions::CSV.comment(Some(b'#')), ParseOptions::new().headers(Headers::None)).unwrap();
    let mut items = reader.push(b"#part").unwrap();
    assert!(items.next_line().unwrap().is_none());
    drop(items);
    let mut items = reader.push(b" continued\nkept\n").unwrap();
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"kept".as_slice())
    );
    assert!(items.next_line().unwrap().is_none());
    assert_eq!(items.session.get().window, b"");
    assert_eq!(items.session.get().need_more_len, None);
    assert_eq!(items.location().byte, b"#part continued\nkept\n".len());
}

#[test]
fn settling_reclaims_outliers_but_preserves_normal_boundary_allocations() {
    let mut large = Vec::with_capacity(256 * 1024);
    large.extend_from_slice(b"tail");
    let large_before = large.capacity();
    reclaim_to_len(&mut large);
    assert_eq!(large, b"tail");
    assert!(large.capacity() >= large.len());
    assert!(large.capacity() <= large_before);
    let mut normal = Vec::with_capacity(1024);
    normal.extend_from_slice(b"tail");
    reclaim_to_len(&mut normal);
    assert_eq!(normal.capacity(), 1024);

    let mut reader = make_reader();
    reader.window = Vec::with_capacity(256 * 1024);
    let window_before = reader.window.capacity();
    let mut items = reader.push(b"partial").unwrap();
    assert!(items.next_line().unwrap().is_none());
    assert_eq!(items.session.get().window, b"partial");
    assert!(items.session.get().window.capacity() >= b"partial".len());
    assert!(items.session.get().window.capacity() <= window_before);
}

#[test]
fn missing_named_filters_still_validate_the_unmatched_records() {
    for split in [false, true] {
        let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
        if split {
            let mut opening = reader.push(b"na").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let input = if split {
            b"me\nba\"d\n".as_slice()
        } else {
            b"name\nba\"d\n".as_slice()
        };
        let mut items = reader.push(input).unwrap();
        let error = items
            .next_matching_line(&Predicate::equals("missing", b"value".to_vec()))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(items.failure().unwrap().kind(), error.kind());
        assert!(items.done);
        assert!(!items.session.get().active);
    }
}

#[test]
fn static_reader_configuration_errors_are_returned_without_starting_an_operation() {
    let error = ByteReader::<Csv>::new(ParseOptions::new().buffer_capacity(0)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[cfg(any(test, feature = "multibyte"))]
#[test]
fn absorption_recognizes_a_multibyte_ending_split_before_its_tail() {
    let mut reader = ByteReader::<Dynamic>::with_options(
        FormatOptions::CSV.record_ending_sequence(b"<E>"),
        ParseOptions::new().headers(Headers::None),
    )
    .unwrap();
    let mut opening = reader.push(b"row<").unwrap();
    assert!(opening.next_line().unwrap().is_none());
    drop(opening);
    let mut items = reader.push(b"E>").unwrap();
    assert!(matches!(items.absorb().unwrap(), Absorbed::Boundary));
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"row".as_slice())
    );
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn reclaim_threshold_preserves_the_slack_budget_inclusively() {
    for (slack, expect_reclaim) in [
        (MAX_RETAINED_SLACK - 1, false),
        (MAX_RETAINED_SLACK, false),
        (MAX_RETAINED_SLACK + 1, true),
    ] {
        assert_eq!(should_reclaim_slack(slack + 4, 4), expect_reclaim);
        let mut buffer = Vec::with_capacity(slack + 4);
        buffer.extend_from_slice(b"tail");
        let capacity = buffer.capacity();
        let allocation = buffer.as_ptr();
        assert_eq!(should_reclaim_slack(capacity, buffer.len()), expect_reclaim);
        reclaim_to_len(&mut buffer);
        assert_eq!(buffer, b"tail");
        if expect_reclaim {
            assert!(buffer.capacity() >= buffer.len());
            assert!(buffer.capacity() <= capacity);
        } else {
            assert!(buffer.capacity() - buffer.len() <= MAX_RETAINED_SLACK);
            assert_eq!(buffer.capacity(), capacity);
            assert_eq!(buffer.as_ptr(), allocation);
        }
    }
}

#[test]
fn resetting_a_partial_record_discards_its_refusal_cache_and_keeps_allocation() {
    let mut reader = make_reader();
    {
        let mut items = reader.push(b"partial").unwrap();
        assert!(items.next_line().unwrap().is_none());
    }
    assert_eq!(reader.need_more_len, NonZeroUsize::new(b"partial".len()));
    let allocation = reader.window.as_ptr();
    let capacity = reader.window.capacity();
    reader.reset();
    assert_eq!(reader.need_more_len, None);
    assert_eq!(reader.window, [] as [u8; 0]);
    assert_eq!(reader.window.capacity(), capacity);
    assert_eq!(reader.window.as_ptr(), allocation);
    assert!(!reader.has_headers());
    let mut items = reader.push(b"new\n").unwrap();
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"new".as_slice())
    );
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn header_views_hide_discovered_names_while_seeking_back_to_the_header() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
    assert!(reader.has_headers());
    {
        let mut items = reader.push(b"name,name\none,two\n").unwrap();
        assert!(items.next_line().unwrap().is_some());
        assert!(items.next_line().unwrap().is_none());
    }
    assert_eq!(reader.header_indices("name"), &[0, 1]);
    reader.seek_to(Location::START).unwrap();
    assert!(reader.stream.core.header_record().is_some());
    assert!(reader.headers().is_none());
    assert_eq!(reader.header_index("name"), None);
    assert_eq!(reader.header_indices("name"), &[] as &[usize]);
    let mut items = reader.push(b"other,other\nthree,four\n").unwrap();
    assert!(items.next_line().unwrap().is_some());
    assert_eq!(items.header_index("name"), None);
    assert_eq!(items.header_indices("other"), &[0, 1]);
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn record_dispatch_uses_the_current_backing_store_without_copying() {
    for split in [false, true] {
        let mut reader = make_reader();
        if split {
            let mut opening = reader.push(b"par").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let mut items = reader.push(b"tial\n").unwrap();
        let mut selected = None;
        assert!(
            items
                .read_record_into(
                    &mut selected,
                    |_, output| {
                        *output = Some("borrowed");
                        Ok(true)
                    },
                    |_, output| {
                        *output = Some("window");
                        Ok(true)
                    },
                )
                .unwrap()
        );
        assert_eq!(selected, Some(if split { "window" } else { "borrowed" }));
        assert!(items.next_line().unwrap().is_some());
        assert!(items.next_line().unwrap().is_none());
    }
}

#[test]
fn refusal_cache_avoids_rescanning_unchanged_bytes_but_not_new_record_bytes() {
    let mut reader = make_reader();
    {
        let mut opening = reader.push(b"partial").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    {
        let mut items = reader.push(b"").unwrap();
        let mut calls = 0;
        assert!(
            !items
                .drive_absorbing(
                    &mut calls,
                    |_, _| panic!("the partial record still needs its window"),
                    |stream, window, at_eof, calls| {
                        *calls += 1;
                        stream.step_advance(window, at_eof, false)
                    },
                )
                .unwrap()
        );
        assert_eq!(calls, 0, "an unchanged refusal must not be reparsed");
        assert!(items.next_line().unwrap().is_none());
    }
    {
        let mut items = reader.push(b"\nnext\n").unwrap();
        let mut calls = 0;
        assert!(
            items
                .drive_absorbing(
                    &mut calls,
                    |_, _| panic!("the split record must be assembled first"),
                    |stream, window, at_eof, calls| {
                        *calls += 1;
                        stream.step_advance(window, at_eof, false)
                    },
                )
                .unwrap()
        );
        assert_eq!(calls, 1);
        assert_eq!(items.session.get().need_more_len, None);
        {
            let reader = items.session.get_mut();
            assert_eq!(
                reader.stream.line(&reader.window).record().unwrap().get(0),
                Some(b"partial".as_slice())
            );
        }
        assert!(items.next_line().unwrap().is_some());
        assert!(items.next_line().unwrap().is_none());
    }
}

#[test]
fn interior_absorption_defers_rescans_only_when_comments_are_disabled() {
    for comment in [None, Some(b'#')] {
        let mut reader =
            ByteReader::<Dynamic>::with_options(FormatOptions::CSV.comment(comment), ParseOptions::new().headers(Headers::None)).unwrap();
        {
            let mut opening = reader.push(b"partial").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let mut items = reader.push(b" continuation").unwrap();
        let mut calls = 0;
        assert!(
            !items
                .drive_absorbing(
                    &mut calls,
                    |_, _| panic!("an unfinished record cannot switch to borrowed"),
                    |stream, window, at_eof, calls| {
                        *calls += 1;
                        assert!(*calls <= 2, "interior scanning must remain bounded");
                        stream.step_advance(window, at_eof, false)
                    },
                )
                .unwrap()
        );
        assert_eq!(calls, usize::from(comment.is_some()));
        items.complete_operation().unwrap();
        assert_eq!(items.session.get().window, b"partial continuation");
    }
}

#[test]
fn text_fast_path_is_enabled_only_after_bom_headers_and_borrowing_are_ready() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
    {
        let mut items = reader.push(b"head\nvalue\n").unwrap();
        assert!(!items.direct_text);
        let mut output = TextRecord::new();
        assert!(items.read_text_record_into(&mut output).unwrap());
        assert_eq!(output.get(0), Some("value"));
        assert!(items.direct_text);
        assert!(!items.read_text_record_into(&mut output).unwrap());
    }

    {
        let mut items = reader.push(b"par").unwrap();
        assert!(items.direct_text);
        assert!(!items.read_text_record_into(&mut TextRecord::new()).unwrap());
    }
    let mut items = reader.push(b"tial\n").unwrap();
    assert!(!items.borrowed);
    assert!(!items.direct_text);
    let mut output = TextRecord::new();
    assert!(items.read_text_record_into(&mut output).unwrap());
    assert_eq!(output.get(0), Some("partial"));
    assert!(!items.read_text_record_into(&mut output).unwrap());
}

#[test]
fn borrowed_text_dispatch_stops_rechecking_settled_stream_guards() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
    let mut items = reader.push(b"header\nfirst\nsecond\n").unwrap();
    let mut output = TextRecord::new();
    let mut direct_calls = 0;
    let mut guarded_calls = 0;
    for (expected, direct, guarded) in [(Some("first"), 0, 1), (Some("second"), 1, 1), (None, 2, 1)] {
        let found = items
            .read_borrowed_text_record_with(
                &mut output,
                |stream, region, at_eof, output| {
                    direct_calls += 1;
                    stream.core.read_window_text::<Csv>(region, at_eof, output)
                },
                |stream, region, at_eof, output| {
                    guarded_calls += 1;
                    stream.step_read_text_record(region, at_eof, output)
                },
            )
            .unwrap();
        assert_eq!(found, expected.is_some());
        if let Some(expected) = expected {
            assert_eq!(output.get(0), Some(expected));
        }
        assert_eq!((direct_calls, guarded_calls), (direct, guarded));
    }
    items.complete_operation().unwrap();
}

#[test]
fn header_driver_rescans_interiors_only_for_comment_dialects() {
    for comment in [None, Some(b'#')] {
        let mut reader = ByteReader::<Dynamic>::with_options(FormatOptions::CSV.comment(comment), ParseOptions::new()).unwrap();
        {
            let mut opening = reader.push(b"partial").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        {
            let mut items = reader.push(b" continuation").unwrap();
            let mut calls = 0;
            assert!(
                !items
                    .drive_headers(|stream, window, at_eof| {
                        calls += 1;
                        assert!(calls <= 2, "header scanning must remain bounded");
                        stream.step_headers(window, at_eof)
                    })
                    .unwrap()
            );
            assert_eq!(calls, 1 + usize::from(comment.is_some()));
            assert!(items.headers().is_none());
            items.complete_operation().unwrap();
            assert_eq!(items.session.get().window, b"partial continuation");
        }
        let mut items = reader.finish().unwrap();
        assert!(items.settle_headers().unwrap());
        assert_eq!(items.headers().unwrap().get(0), Some(b"partial continuation".as_slice()));
        assert!(items.next_line().unwrap().is_none());
    }
}

#[test]
fn buffered_header_errors_propagate_with_exact_kind_and_location() {
    for rejected_bom in [false, true] {
        let mut reader = ByteReader::<Dynamic>::with_options(FormatOptions::CSV.read_bom(ReadBom::Reject), ParseOptions::new()).unwrap();
        let (prefix, rest, kind) = if rejected_bom {
            (b"\xef".as_slice(), b"\xbb\xbfheader\n".as_slice(), ErrorKind::RejectedBom)
        } else {
            (
                b"\"header".as_slice(),
                b"\"bad\n".as_slice(),
                ErrorKind::UnexpectedByteAfterQuote(b'b'),
            )
        };
        {
            let mut opening = reader.push(prefix).unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let mut items = reader.push(rest).unwrap();
        let error = items.settle_headers().unwrap_err();
        assert_eq!(error.kind(), kind);
        let failure = items.failure().unwrap();
        assert_eq!(failure.kind(), error.kind());
        assert_eq!(failure.location(), error.location());
        assert_eq!(error.location().record, 0);
        assert_eq!(error.location().field, 0);
        if rejected_bom {
            assert_eq!(error.location(), Location::START);
        } else {
            assert_eq!(error.location().byte, b"\"header\"".len());
        }
        items.finish_failed();
    }
}

#[test]
fn buffering_limit_errors_propagate_while_settling_a_named_header() {
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().limits(Limits::new(4, 64, 4))).unwrap();
    {
        let mut opening = reader.push(b"head").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    let mut items = reader.push(b"more-and-more").unwrap();
    let error = items.next_matching_line(&Predicate::equals("head", b"value".to_vec())).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(items.failure().unwrap().location(), error.location());
    assert_eq!(error.location().byte, 5);
    assert!(items.done);
    assert!(!items.session.get().active);
}

#[test]
fn buffered_header_absorption_propagates_exhaustion_after_a_completed_comment() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.comment(Some(b'#')),
        ParseOptions::new().limits(Limits::new(4, 4, 8)),
    )
    .unwrap();
    {
        let mut opening = reader.push(b"#\n\"a").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    let mut items = reader.push(b"bcdxyz").unwrap();
    let mut full_window_needs_more = false;
    let error = items
        .drive_headers(|stream, window, at_eof| {
            if window.len() == stream.window_bound() {
                full_window_needs_more = true;
                return Ok(false);
            }
            stream.step_headers(window, at_eof)
        })
        .unwrap_err();
    assert!(full_window_needs_more);
    assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    assert_eq!(items.failure().unwrap().kind(), error.kind());
    assert_eq!(items.failure().unwrap().location(), error.location());
    items.finish_failed();
}

#[test]
fn completed_comment_prefix_is_compacted_before_measuring_record_window_bound() {
    let mut reader = ByteReader::with_options(
        FormatOptions::CSV.comment(Some(b'#')),
        ParseOptions::new().limits(Limits::new(5, 5, 8)),
    )
    .unwrap();
    {
        let mut opening = reader.push(b"#123\n\"a").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    {
        let mut rest = reader.push(b"b\"\n1\n").unwrap();
        let mut row = rest.next_line().unwrap().unwrap();
        assert_eq!(row.record().unwrap().get(0), Some(b"1".as_slice()));
        assert!(rest.next_line().unwrap().is_none());
    }
    assert_eq!(reader.headers().unwrap().get(0), Some(b"ab".as_slice()));
}

#[test]
fn one_byte_eof_records_release_the_entire_absorbed_window() {
    let mut reader = make_reader();
    {
        let mut items = reader.push(b"x").unwrap();
        assert!(items.next_line().unwrap().is_none());
    }
    let mut items = reader.finish().unwrap();
    assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().get(0), Some(b"x".as_slice()));
    assert!(items.next_line().unwrap().is_none());
    assert_eq!(items.session.get().window, [] as [u8; 0]);
    assert_eq!(items.session.get().stream.consumed, 1);
    assert_eq!(items.session.get().need_more_len, None);
}

#[test]
fn absorbing_settlement_reclaims_outliers_even_without_a_consumed_prefix() {
    let mut reader = make_reader();
    {
        let mut items = reader.push(b"partial").unwrap();
        assert!(items.next_line().unwrap().is_none());
    }
    reader.window.reserve_exact(256 * 1024);
    let mut items = reader.push(b"").unwrap();
    assert!(!items.borrowed);
    assert!(items.next_line().unwrap().is_none());
    assert_eq!(items.session.get().window, b"partial");
    assert_eq!(items.session.get().window.capacity(), b"partial".len());
    assert_eq!(items.session.get().stream.consumed, 0);
}

#[test]
fn borrowed_reset_recovery_still_drops_the_completed_chunk_operation() {
    struct ObservedChunk<'a> {
        bytes: &'a [u8],
        dropped: &'a Cell<bool>,
    }
    impl AsRef<[u8]> for ObservedChunk<'_> {
        fn as_ref(&self) -> &[u8] {
            self.bytes
        }
    }
    impl Drop for ObservedChunk<'_> {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    let dropped = Cell::new(false);
    let mut reader = make_reader();
    let mut items = reader
        .push(ObservedChunk {
            bytes: b"value\n",
            dropped: &dropped,
        })
        .unwrap();
    assert!(items.next_line().unwrap().is_some());
    assert!(items.next_line().unwrap().is_none());
    assert!(items.into_reset_reader().is_none());
    assert!(dropped.get(), "a borrowed recovery attempt must run normal operation cleanup");
    assert!(!reader.active);
    assert!(reader.failure().is_none());
}

#[test]
fn abandoning_a_leading_empty_record_preserves_its_newline_location() {
    let mut reader = make_reader();
    let mut items = reader.push(b"\nnext\n").unwrap();
    assert!(items.next_line().unwrap().is_some());
    let location = items.location();
    assert_eq!(location.byte, 1);
    assert_eq!(location.line, 2);
    drop(items);
    let error = reader.failure().unwrap();
    assert_eq!(error.kind(), ErrorKind::Cancelled);
    assert_eq!(error.location(), location);
    assert_eq!(reader.stream.core.window_anchor(), reader.stream.core.byte_offset());
}

#[test]
fn cancellation_retains_skipped_and_embedded_lines_on_both_window_paths() {
    for split in [0, 12] {
        let input = b"#\nskip\n\"one\ntwo\"\nnext\n";
        let mut reader = ByteReader::with_options(FormatOptions::COMMENTED_CSV, ParseOptions::new().headers(Headers::None)).unwrap();
        let predicate = Predicate::equals(0, b"one\ntwo".to_vec());
        if split != 0 {
            assert!(
                reader
                    .push(&input[..split])
                    .unwrap()
                    .next_matching_line(&predicate)
                    .unwrap()
                    .is_none()
            );
        }
        let mut items = reader.push(&input[split..]).unwrap();
        let mut line = items.next_matching_line(&predicate).unwrap().unwrap();
        assert_eq!(line.record().unwrap().get(0), Some(b"one\ntwo".as_slice()));
        assert_eq!(items.borrowed, split == 0);
        let location = items.location();
        assert_eq!(
            location,
            Location {
                byte: 17,
                line: 5,
                record: 2,
                field: 0
            }
        );
        drop(items);
        let error = reader.failure().unwrap();
        assert_eq!(error.kind(), ErrorKind::Cancelled);
        assert_eq!(error.location(), location);
    }
}

#[test]
fn abandoning_a_buffered_multiline_record_uses_window_coordinates() {
    let mut reader = make_reader();
    {
        let mut opening = reader.push(b"prefix\n\"split\n").unwrap();
        assert!(opening.next_line().unwrap().is_some());
        assert!(opening.next_line().unwrap().is_none());
    }
    let mut items = reader.push(b"tail\",field\nnext\n").unwrap();
    assert!(!items.borrowed);
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"split\ntail".as_slice())
    );
    assert!(!items.borrowed);
    let location = items.location();
    assert_eq!(location.byte, b"prefix\n\"split\ntail\",field\n".len());
    assert_eq!(location.line, 4);
    drop(items);
    assert_eq!(reader.failure().unwrap().kind(), ErrorKind::Cancelled);
    assert_eq!(reader.failure().unwrap().location(), location);
}

#[test]
fn buffered_filtering_records_the_literal_search_watermark() {
    let mut reader = ByteReader::<Csv>::new(
        ParseOptions::new()
            .headers(Headers::None)
            .field_count(crate::config::FieldCount::Flexible),
    )
    .unwrap();
    {
        let mut opening = reader.push(b"no").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    let predicate = Predicate::equals(0, b"wanted".to_vec());
    let mut items = reader.push(b"pe\nwanted\n").unwrap();
    assert!(!items.borrowed);
    assert_eq!(
        items.next_matching_line(&predicate).unwrap().unwrap().record().unwrap().get(0),
        Some(b"wanted".as_slice())
    );
    assert_eq!(
        items.session.get().stream.filter_scanned_to,
        b"no".len(),
        "the retained prefix was searched once before absorption"
    );
    assert!(items.next_matching_line(&predicate).unwrap().is_none());
}

#[test]
fn incomplete_bom_and_headers_keep_guarded_text_dispatch_enabled() {
    for bom in [false, true] {
        let mut reader =
            ByteReader::<Csv>::new(ParseOptions::new().headers(if bom { Headers::None } else { Headers::FirstRecord })).unwrap();
        let mut items = reader.push(if bom { b"\xef".as_slice() } else { b"head" }).unwrap();
        let mut output = TextRecord::new();
        assert!(!items.read_borrowed_text_record(&mut output).unwrap());
        assert_eq!(items.session.get().stream.bom_resolved, !bom);
        assert_eq!(items.session.get().stream.headers_resolved, bom);
        assert!(
            !items.direct_text,
            "neither an incomplete BOM nor an incomplete header may bypass guards"
        );
        items.complete_operation().unwrap();
    }
}

#[test]
fn comment_absorption_compacts_headers_before_returning_to_borrowed_input() {
    for headers in [Headers::None, Headers::FirstRecord] {
        let mut reader =
            ByteReader::<Dynamic>::with_options(FormatOptions::CSV.comment(Some(b'#')), ParseOptions::new().headers(headers.clone()))
                .unwrap();
        {
            let mut opening = reader.push(b"\xef").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let mut items = reader.push(b"\xbb\xbf#unfinished comment").unwrap();
        assert!(!items.borrowed);
        if headers == Headers::FirstRecord {
            assert!(!items.settle_headers().unwrap());
        } else {
            assert!(!items.advance_absorbing().unwrap());
        }
        assert!(items.borrowed);
        assert_eq!(items.session.get().window, [] as [u8; 0]);
        assert_eq!(
            items.session.get().stream.consumed + items.bytes.as_ref().len() - items.absorbed,
            b"\xef\xbb\xbf#unfinished comment".len()
        );
        assert!(items.session.get().stream.consumed > 0);
        assert_eq!(items.session.get().need_more_len, None);
        assert_eq!(items.direct_text, headers == Headers::None);
        items.complete_operation().unwrap();
        assert_eq!(
            items.session.get().stream.consumed + items.session.get().window.len(),
            b"\xef\xbb\xbf#unfinished comment".len()
        );
        drop(items);
        let mut items = reader.push(b"\nname\nvalue\n").unwrap();
        if headers == Headers::None {
            assert_eq!(
                items.next_line().unwrap().unwrap().record().unwrap().get(0),
                Some(b"name".as_slice())
            );
        }
        assert_eq!(
            items.next_line().unwrap().unwrap().record().unwrap().get(0),
            Some(b"value".as_slice())
        );
        assert!(items.next_line().unwrap().is_none());
    }
}

#[test]
fn named_column_resolution_uses_its_backing_store_and_reuses_a_hot_cache() {
    for split in [false, true] {
        let mut reader = make_reader();
        reader.set_headers(ByteRecord::from_iter(["name"]));
        if split {
            let mut opening = reader.push(b"par").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let input = if split { b"tial\n".as_slice() } else { b"value\n".as_slice() };
        let mut items = reader.push(input).unwrap();
        let expected = if split { b"par".as_slice() } else { input };
        let expected_allocation = if split {
            items.session.get().window.as_ptr()
        } else {
            input.as_ptr()
        };
        let mut resolutions = 0;
        assert!(
            items
                .settle_filter_column_with(b"name", |core, buffer, name| {
                    resolutions += 1;
                    assert_eq!(buffer, expected);
                    assert_eq!(buffer.as_ptr(), expected_allocation);
                    assert_eq!(name, b"name");
                    core.resolve_named_filter_column(buffer, name)
                })
                .unwrap()
        );
        assert_eq!(resolutions, 1);
        assert!(
            items
                .settle_filter_column_with(b"name", |_, _, _| { panic!("a hot named-column cache must not be resolved again") })
                .unwrap()
        );
        let predicate = Predicate::equals("name", if split { b"partial" } else { b"value".as_slice() }.to_vec());
        assert!(items.next_matching_line(&predicate).unwrap().is_some());
        assert!(items.next_matching_line(&predicate).unwrap().is_none());
    }
}

#[test]
fn named_column_resolution_latches_and_rebases_nonduplicate_failures() {
    let mut reader = make_reader();
    reader.set_headers(ByteRecord::from_iter(["name"]));
    let mut items = reader.push(b"value\n").unwrap();
    items.session.get_mut().stream.consumed = 19;
    let error = items
        .settle_filter_column_with(b"name", |_, _, _| {
            Err(Error::new(
                ErrorKind::UnexpectedQuote,
                Location {
                    byte: 2,
                    line: 1,
                    record: 0,
                    field: 0,
                },
            ))
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 21);
    let repeated = items.next_line().unwrap_err();
    assert_eq!(repeated.kind(), ErrorKind::ParserFailed);
    assert_eq!(repeated.location(), error.location());
}

#[test]
fn provided_column_resolution_precedes_waiting_for_a_split_bom() {
    let mut reader = make_reader();
    reader.set_headers(ByteRecord::from_iter(["name"]));
    let predicate = Predicate::equals("name", b"value".to_vec());
    {
        let mut items = reader.push(b"\xef").unwrap();
        assert!(items.next_matching_line(&predicate).unwrap().is_none());
        assert_eq!(
            items.session.get().stream.core.cached_filter_column(b"name"),
            Some(0),
            "provided headers resolve independently of incomplete stream BOM bytes"
        );
        assert!(!items.session.get().stream.bom_resolved);
        assert!(items.failure().is_none());
    }
    let mut items = reader.push(b"\xbb\xbfvalue\n").unwrap();
    assert_eq!(
        items.next_matching_line(&predicate).unwrap().unwrap().record().unwrap().get(0),
        Some(b"value".as_slice())
    );
    assert!(items.next_matching_line(&predicate).unwrap().is_none());
}

#[test]
fn settlement_caches_data_refusals_but_never_comment_overlap() {
    for comment in [false, true] {
        let mut reader = ByteReader::<Dynamic>::with_options(
            FormatOptions::CSV.comment(comment.then_some(b'#')),
            ParseOptions::new().headers(Headers::None),
        )
        .unwrap();
        let mut items = reader.push(if comment { b"#unfinished".as_slice() } else { b"partial" }).unwrap();
        assert!(!items.advance_any().unwrap());
        assert!(items.borrowed);
        items.settle().unwrap();
        assert_ne!(items.session.get().window, [] as [u8; 0]);
        assert_eq!(
            items.session.get().need_more_len,
            if comment {
                None
            } else {
                NonZeroUsize::new(items.session.get().window.len())
            }
        );
        items.settle().unwrap();
        assert_eq!(
            items.session.get().need_more_len,
            if comment {
                None
            } else {
                NonZeroUsize::new(items.session.get().window.len())
            }
        );
        items.complete_operation().unwrap();
    }
}

#[test]
fn settling_a_positioned_split_record_releases_only_its_consumed_prefix() {
    let mut reader = make_reader();
    {
        let mut opening = reader.push(b"old").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    let mut items = reader.push(b"\nnew\n").unwrap();
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"old".as_slice())
    );
    assert!(!items.borrowed);
    items.settle().unwrap();
    assert_eq!(items.session.get().stream.consumed, b"old\n".len());
    assert_eq!(items.session.get().window, b"n");
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"new".as_slice())
    );
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn header_comment_handoff_rebases_at_the_exact_absorption_boundary() {
    let mut reader = ByteReader::<Dynamic>::with_options(FormatOptions::CSV.comment(Some(b'#')), ParseOptions::new()).unwrap();
    {
        let mut opening = reader.push(b"#").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    let input = b"ab";
    let mut items = reader.push(input).unwrap();
    assert!(!items.borrowed);
    let mut boundary = None;
    assert!(
        !items
            .drive_headers(|stream, window, at_eof| {
                let settled = stream.step_headers(window, at_eof)?;
                if window.ends_with(input)
                    && let Some(prefix) = stream.core.ignored_prefix()
                {
                    boundary = Some(window.len().saturating_sub(prefix.max(stream.core.byte_offset())));
                }
                Ok(settled)
            })
            .unwrap()
    );
    assert_eq!(boundary, Some(input.len()));
    assert!(items.borrowed);
    assert_eq!(items.session.get().window, [] as [u8; 0]);
    assert_eq!(items.session.get().stream.consumed, b"#".len());
    items.complete_operation().unwrap();
    drop(items);
    let mut items = reader.push(b"\nname\nvalue\n").unwrap();
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"value".as_slice())
    );
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn record_comment_handoff_compacts_at_the_exact_absorption_boundary() {
    let mut reader =
        ByteReader::<Dynamic>::with_options(FormatOptions::CSV.comment(Some(b'#')), ParseOptions::new().headers(Headers::None)).unwrap();
    {
        let mut opening = reader.push(b"#").unwrap();
        assert!(opening.next_line().unwrap().is_none());
    }
    let input = b"ab";
    let mut items = reader.push(input).unwrap();
    assert!(!items.borrowed);
    let mut boundary = None;
    let mut window_steps = 0;
    assert!(
        !items
            .drive_absorbing(
                &mut (),
                |this, ()| this.advance_any(),
                |stream, window, at_eof, ()| {
                    window_steps += 1;
                    assert!(window_steps <= 3, "comment handoff must make progress");
                    assert!(window.len() <= b"#".len() + input.len());
                    let outcome = stream.step_advance(window, at_eof, false)?;
                    if window.ends_with(input)
                        && let Some(prefix) = stream.core.ignored_prefix()
                    {
                        boundary = Some(window.len().saturating_sub(prefix.max(stream.core.byte_offset())));
                    }
                    Ok(outcome)
                },
            )
            .unwrap()
    );
    assert_eq!(boundary, Some(input.len()));
    assert!(items.borrowed);
    assert_eq!(items.session.get().window, [] as [u8; 0]);
    assert_eq!(items.session.get().stream.consumed, b"#".len());
    items.complete_operation().unwrap();
    drop(items);
    let mut items = reader.push(b"\nvalue\n").unwrap();
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"value".as_slice())
    );
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn empty_settlement_clears_real_data_checkpoints_on_every_record_surface() {
    fn check<B: AsRef<[u8]>, F: CsvFormat>(items: &mut ReaderItems<'_, B, F>, surface: RecordSurface, expected: &[u8], consumed: usize) {
        match surface {
            RecordSurface::Line => assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().get(0), Some(expected)),
            RecordSurface::ByteRecord => {
                let mut output = ByteRecord::new();
                assert!(items.read_byte_record_into(&mut output).unwrap());
                assert_eq!(output.get(0), Some(expected));
            }
            RecordSurface::TextRecord => {
                let mut output = TextRecord::new();
                assert!(items.read_text_record_into(&mut output).unwrap());
                assert_eq!(output.get(0).unwrap().as_bytes(), expected);
            }
            RecordSurface::MatchingLine => unreachable!("UNFILTERED_SURFACES omits MatchingLine"),
        }

        for _ in 0..2 {
            items.settle().unwrap();
            assert_eq!(items.session.get().window, [] as [u8; 0]);
            assert_eq!(items.session.get().stream.consumed, consumed);
            assert!(!items.session.get().stream.core.has_data_checkpoint_at(0));
            assert_eq!(items.session.get().need_more_len, None);
            assert!(items.failure().is_none());
        }
        assert!(items.next_line().unwrap().is_none());
    }

    for surface in UNFILTERED_SURFACES {
        for split in [false, true] {
            let mut reader = ByteReader::<Dynamic>::with_options(
                FormatOptions::CSV.read_bom(ReadBom::Preserve),
                ParseOptions::new().headers(Headers::None),
            )
            .unwrap();
            if split {
                let mut opening = reader.push(b"row").unwrap();
                assert!(opening.next_line().unwrap().is_none());
            }
            let mut items = reader.push(if split { b"\n".as_slice() } else { b"row\n" }).unwrap();
            check(&mut items, surface, b"row", b"row\n".len());
        }
        let mut reader = make_reader();
        {
            let mut opening = reader.push(b"tail").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let mut items = reader.finish().unwrap();
        check(&mut items, surface, b"tail", b"tail".len());
    }
}

#[test]
fn completion_errors_from_caller_byte_views_are_returned_not_panicked() {
    // AsRef permits a caller's safe byte view to expand between inspections.
    struct ExpandingView<'a> {
        initial: &'a [u8],
        expanded: &'a [u8],
        inspected: Cell<bool>,
    }
    impl AsRef<[u8]> for ExpandingView<'_> {
        fn as_ref(&self) -> &[u8] {
            if self.inspected.replace(true) {
                self.expanded
            } else {
                self.initial
            }
        }
    }

    let initial = Vec::new();
    for surface in ALL_SURFACES {
        let mut reader = ByteReader::<Dynamic>::with_options(
            FormatOptions::CSV.read_bom(ReadBom::Preserve),
            ParseOptions::new()
                .headers(Headers::None)
                .field_count(crate::config::FieldCount::MatchFirst)
                .limits(Limits::new(4, 64, 4)),
        )
        .unwrap();
        let bound = reader.stream.window_bound();
        let expanded = vec![b'x'; bound + 1];
        let mut items = reader
            .push(ExpandingView {
                initial: &initial,
                expanded: &expanded,
                inspected: Cell::new(false),
            })
            .unwrap();
        let error = match surface {
            RecordSurface::Line => items.next_line().unwrap_err(),
            RecordSurface::MatchingLine => items.next_matching_line(&Predicate::equals(0, b"wanted".to_vec())).unwrap_err(),
            RecordSurface::ByteRecord => items.read_byte_record_into(&mut ByteRecord::new()).unwrap_err(),
            RecordSurface::TextRecord => items.read_text_record_into(&mut TextRecord::new()).unwrap_err(),
        };
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
        assert_eq!(error.location().byte, 5);
        assert_eq!(error.location().line, 1);
        assert_eq!(items.session.get().window, expanded[..bound], "{surface:?}");
        assert!(items.done);
        assert!(!items.session.get().active);
        assert_eq!(items.failure().unwrap().location(), error.location());
        assert_eq!(items.next_line().unwrap_err().kind(), ErrorKind::ParserFailed);
        drop(items);
        assert_eq!(reader.push(b"row\n").unwrap_err().kind(), ErrorKind::ParserFailed);
    }
}

#[test]
fn settled_syntax_errors_are_reported_before_lazy_positioning_or_projection() {
    for path in 0..3 {
        let mut reader = make_reader();
        let input = match path {
            0 => b"ba\"d\n".as_slice(),
            1 => {
                let mut opening = reader.push(b"first").unwrap();
                assert!(opening.next_line().unwrap().is_none());
                b"\nba\"d\n"
            }
            _ => {
                let mut opening = reader.push(b"ba").unwrap();
                assert!(opening.next_line().unwrap().is_none());
                b"\"d\n"
            }
        };
        let mut items = reader.push(input).unwrap();
        if path == 1 {
            assert_eq!(
                items.next_line().unwrap().unwrap().record().unwrap().get(0),
                Some(b"first".as_slice())
            );
        }
        let error = if path == 0 {
            items.advance_any().unwrap_err()
        } else {
            items.next_line().unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(error.location().byte, if path == 1 { 8 } else { 2 });
        assert_eq!(error.location().line, if path == 1 { 2 } else { 1 });
        assert_eq!(items.failure().unwrap().kind(), error.kind());
        assert_eq!(items.failure().unwrap().location(), error.location());
        assert_eq!(
            items
                .next_matching_line(&Predicate::equals(0, b"unmatched".to_vec()))
                .unwrap_err()
                .kind(),
            ErrorKind::ParserFailed
        );
        assert!(items.done);
        assert!(!items.session.get().active);
    }
}

#[test]
fn literal_search_skips_the_first_unmatched_record_without_parsing_it() {
    let mut reader = ByteReader::<Dynamic>::with_options(
        FormatOptions::CSV.read_bom(ReadBom::Preserve),
        ParseOptions::new()
            .headers(Headers::None)
            .field_count(crate::config::FieldCount::Flexible),
    )
    .unwrap();
    let mut items = reader.push(b"unused\nwanted\n").unwrap();
    let predicate = Predicate::equals(0, b"wanted".to_vec());
    assert_eq!(
        items.next_matching_line(&predicate).unwrap().unwrap().record().unwrap().get(0),
        Some(b"wanted".as_slice())
    );
    assert_eq!(items.session.get().stream.core.streaming_work.parse_attempts, 1);
    assert_eq!(items.session.get().stream.core.streaming_work.parse_bytes, b"wanted\n".len());
    assert!(items.next_matching_line(&predicate).unwrap().is_none());
}

#[test]
fn deferred_decode_failures_release_the_still_positioned_record() {
    #[derive(Debug)]
    struct RejectedValue;
    impl<'record> crate::encoding::CsvDecode<'record> for RejectedValue {
        fn csv_decode<R>(_: &R) -> Result<Self, Error>
        where
            R: crate::encoding::DecodeRecord<'record> + ?Sized,
        {
            Err(Error::detailed(ErrorKind::Decode, "value rejected"))
        }

        fn field_names() -> &'static [&'static str] {
            &["value"]
        }
    }

    for split in [false, true] {
        let mut reader = make_reader();
        if split {
            let mut opening = reader.push(b"val").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        let mut items = reader
            .push(if split { b"ue\nnext\n".as_slice() } else { b"value\nnext\n" })
            .unwrap();
        let error = items.next_line().unwrap().unwrap().decoded::<RejectedValue>().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Decode);
        assert!(error.to_string().contains("value rejected"));
        assert_ne!(
            items.session.get().stream.core.window_anchor(),
            items.session.get().stream.core.byte_offset()
        );
        let replay = items.next_line().unwrap_err();
        assert_eq!(replay.kind(), ErrorKind::ParserFailed);
        assert_eq!(replay.location(), error.location());
        assert_eq!(
            items.session.get().stream.core.window_anchor(),
            items.session.get().stream.core.byte_offset()
        );
        assert!(items.done);
        assert!(!items.session.get().active);
    }
}

#[test]
fn reader_finishes_the_buffered_record_before_borrowing_the_chunk() {
    fn read(items: &mut ReaderItems<'_, &[u8], Csv>, surface: RecordSurface, expected: &[u8]) {
        match surface {
            RecordSurface::Line => assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().get(0), Some(expected)),
            RecordSurface::ByteRecord => {
                let mut output = ByteRecord::new();
                assert!(items.read_byte_record_into(&mut output).unwrap());
                assert_eq!(output.get(0), Some(expected));
            }
            RecordSurface::TextRecord => {
                let mut output = TextRecord::new();
                assert!(items.read_text_record_into(&mut output).unwrap());
                assert_eq!(output.get(0).map(str::as_bytes), Some(expected));
            }
            RecordSurface::MatchingLine => assert_eq!(
                items
                    .next_matching_line(&Predicate::equals(0, expected.to_vec()))
                    .unwrap()
                    .unwrap()
                    .record()
                    .unwrap()
                    .get(0),
                Some(expected)
            ),
        }
    }

    for surface in ALL_SURFACES {
        let mut reader = make_reader();
        {
            let mut opening = reader.push(b"par").unwrap();
            assert!(opening.next_line().unwrap().is_none());
        }
        assert_eq!(reader.need_more_len, NonZeroUsize::new(b"par".len()));
        {
            let mut growing = reader.push(b"tial").unwrap();
            assert!(!growing.advance_any().unwrap());
            assert!(!growing.borrowed);
            assert_eq!(growing.session.get().window, b"partial");
            assert_eq!(growing.session.get().stream.core.byte_offset(), 0);
            assert_eq!(growing.session.get().need_more_len, NonZeroUsize::new(b"par".len()));
            growing.complete_operation().unwrap();
        }
        assert_eq!(reader.need_more_len, NonZeroUsize::new(b"partial".len()));
        let mut items = reader.push(b"\nnext\n".as_slice()).unwrap();
        read(&mut items, surface, b"partial");
        assert!(!items.borrowed);
        assert_eq!(items.session.get().need_more_len, None);
        read(&mut items, surface, b"next");
        assert!(items.borrowed);
        assert_eq!(items.session.get().need_more_len, None);
        assert_eq!(items.session.get().window, [] as [u8; 0]);
        assert_eq!(items.session.get().stream.consumed, b"partial\n".len());
        assert!(items.next_line().unwrap().is_none());
    }
}

#[test]
fn borrowed_settlement_reclaims_actual_scratch_after_an_escaped_outlier() {
    let repetitions = 32 * 1024;
    let mut input = vec![b'"'];
    for _ in 0..repetitions {
        input.extend_from_slice(b"a\"\"");
    }
    input.extend_from_slice(b"\"\nsmall\ntail");
    let mut reader = ByteReader::<Csv>::new(
        ParseOptions::new()
            .headers(Headers::None)
            .limits(Limits::new(512 * 1024, 256 * 1024, 8)),
    )
    .unwrap();
    let mut items = reader.push(input.as_slice()).unwrap();
    {
        let mut line = items.next_line().unwrap().unwrap();
        let record = line.record().unwrap();
        let value = record.get(0).unwrap();
        assert_eq!(value.len(), repetitions * 2);
        assert_eq!(&value[..2], b"a\"");
        assert_eq!(&value[value.len() - 2..], b"a\"");
    }
    let grown = items.session.get().stream.core.scratch_capacity_for_testing();
    assert!(grown >= repetitions * 2);
    assert!(crate::reclaim::should_reclaim(grown, 0));
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"small".as_slice())
    );
    assert!(items.borrowed);
    assert_eq!(items.session.get().stream.core.scratch_capacity_for_testing(), grown);
    assert!(items.next_line().unwrap().is_none());
    assert!(items.done);
    assert!(!items.borrowed);
    assert_eq!(items.session.get().window, b"tail");
    let retained = items.session.get().stream.core.scratch_capacity_for_testing();
    assert_eq!(retained, 8 * 1024);
    assert!(retained < grown);
    drop(items);
    let mut items = reader.push(b"\n").unwrap();
    assert_eq!(
        items.next_line().unwrap().unwrap().record().unwrap().get(0),
        Some(b"tail".as_slice())
    );
    assert!(items.next_line().unwrap().is_none());
}

#[test]
fn reset_retains_grown_span_capacity_and_matches_a_fresh_engine() {
    let mut wide = Vec::new();
    for col in 0..64 {
        if col > 0 {
            wide.push(b',');
        }
        wide.extend_from_slice(b"val");
    }
    wide.push(b'\n');

    // Wide row grows span storage; reset keeps capacity while matching a fresh reader.
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).unwrap();
    {
        let mut items = reader.push(wide.as_slice()).unwrap();
        assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().len(), 64);
        assert!(items.next_line().unwrap().is_none());
    }
    let grown_spans = reader.stream.core.span_capacity_for_testing();
    assert!(grown_spans >= 64);
    reader.reset();
    assert!(reader.stream.core.span_capacity_for_testing() >= grown_spans);
    let fresh = ByteReader::<Csv>::new(ParseOptions::new()).unwrap();
    assert_eq!(reader.location(), fresh.location());
    {
        let mut items = reader.push(b"a,b\n").unwrap();
        let mut line = items.next_line().unwrap().unwrap();
        assert_eq!(line.record().unwrap().get(0), Some(b"a".as_slice()));
        assert_eq!(line.record().unwrap().get(1), Some(b"b".as_slice()));
        assert!(items.next_line().unwrap().is_none());
    }

    // Header discovery, error clearing, and provided headers with MatchFirst all reset cleanly.
    let mut with_headers = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::FirstRecord)).unwrap();
    {
        let mut items = with_headers.push(b"h1,h2\nbad\"quote,x\n").unwrap();
        assert_eq!(items.next_line().unwrap_err().kind(), ErrorKind::UnexpectedQuote);
    }
    assert!(with_headers.failure().is_some());
    with_headers.reset();
    assert!(with_headers.failure().is_none());
    assert!(with_headers.headers().is_none());
    {
        let mut items = with_headers.push(b"k1,k2\nv1,v2\n").unwrap();
        let mut line = items.next_line().unwrap().unwrap();
        assert_eq!(line.record().unwrap().get(0), Some(b"v1".as_slice()));
        assert_eq!(items.headers().unwrap().get(0), Some(b"k1".as_slice()));
        assert!(items.next_line().unwrap().is_none());
    }

    let provided = ByteRecord::from_iter(["c1", "c2"]);
    let mut with_provided = ByteReader::<Csv>::new(
        ParseOptions::new()
            .headers(Headers::Provided(provided))
            .field_count(crate::config::FieldCount::MatchFirst),
    )
    .unwrap();
    {
        let mut items = with_provided.push(b"1,2\n").unwrap();
        assert_eq!(items.next_line().unwrap().unwrap().record().unwrap().len(), 2);
        assert!(items.next_line().unwrap().is_none());
    }
    with_provided.reset();
    {
        let mut items = with_provided.push(b"only_one\nx,y\n").unwrap();
        assert_eq!(
            items.next_line().unwrap_err().kind(),
            ErrorKind::FieldCountMismatch { expected: 2, actual: 1 }
        );
    }

    #[cfg(any(test, feature = "serde"))]
    {
        #[derive(Debug, PartialEq, serde::Deserialize)]
        struct Pair {
            a: u32,
            b: u32,
        }
        let mut serde_reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::FirstRecord)).unwrap();
        {
            let mut items = serde_reader.push(b"a,b\n1,2\n").unwrap();
            let row: Pair = items.next_line().unwrap().unwrap().deserialized().unwrap();
            assert_eq!(row, Pair { a: 1, b: 2 });
            assert!(items.next_line().unwrap().is_none());
        }
        serde_reader.reset();
        {
            let mut items = serde_reader.push(b"b,a\n9,8\n").unwrap();
            let row: Pair = items.next_line().unwrap().unwrap().deserialized().unwrap();
            assert_eq!(row, Pair { a: 8, b: 9 });
            assert!(items.next_line().unwrap().is_none());
        }
    }
}

#[test]
fn incremental_large_record_preserves_growth_headroom_and_reclaims_after_drain() {
    assert!(!should_reclaim_slack(256 * 1024, 132 * 1024));
    assert!(should_reclaim_slack(256 * 1024, 0));
    assert!(should_reclaim_slack(512 * 1024, 64 * 1024));

    let total = 384 * 1024;
    let mut input = vec![b'z'; total + 1];
    input[total] = b'\n';

    let mut reader = ByteReader::<Csv>::new(
        ParseOptions::new()
            .headers(Headers::None)
            .limits(Limits::new(total + 16, total + 16, 8)),
    )
    .unwrap();
    let mut capacity_changes = 0usize;
    let mut last_capacity = reader.window.capacity();
    let mut seen = 0usize;

    for chunk in input.chunks(4 * 1024) {
        let mut items = reader.push(chunk).unwrap();
        while let Some(mut line) = items.next_line().unwrap() {
            let record = line.record().unwrap();
            assert_eq!(record.len(), 1);
            assert_eq!(record.get(0).unwrap().len(), total);
            seen += 1;
        }
        drop(items);
        let current_capacity = reader.window.capacity();
        if current_capacity != last_capacity {
            capacity_changes += 1;
            last_capacity = current_capacity;
        }
    }

    assert_eq!(seen, 1);
    assert!(
        capacity_changes <= 12,
        "expected logarithmic reallocations while growing 384 KiB in 4 KiB chunks, got {capacity_changes}"
    );
    assert!(reader.window.is_empty());
    assert_eq!(reader.window.capacity(), 0);
}

#[test]
fn dropping_reader_items_does_not_call_as_ref_on_shrinking_or_panicking_buffer() {
    struct HostileBuffer<'a> {
        armed: &'a Cell<bool>,
        panic_when_armed: bool,
        payload: &'a [u8],
        empty: &'a [u8],
    }

    impl AsRef<[u8]> for HostileBuffer<'_> {
        fn as_ref(&self) -> &[u8] {
            if !self.armed.get() {
                self.payload
            } else if self.panic_when_armed {
                panic!("as_ref called during drop");
            } else {
                self.empty
            }
        }
    }

    let payload = ["row1", "row2", ""].join("\n").into_bytes();
    let empty = Vec::new();
    for panic_when_armed in [false, true] {
        let armed = Cell::new(false);
        let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).unwrap();
        {
            let mut items = reader
                .push(HostileBuffer {
                    armed: &armed,
                    panic_when_armed,
                    payload: &payload,
                    empty: &empty,
                })
                .unwrap();
            let mut line = items.next_line().unwrap().unwrap();
            assert_eq!(line.record().unwrap().get(0), Some(b"row1".as_slice()));
            armed.set(true);
            // Drop `items` early while borrowed — must not call `as_ref()`.
        }
        assert_eq!(reader.failure().unwrap().kind(), ErrorKind::Cancelled);
    }
}

#[test]
fn boundary_work_stays_linear_for_byte_by_byte_stream() {
    use core::fmt::Write as _;

    const NUM_RECORDS: usize = if cfg!(miri) { 12 } else { 200 };
    let mut document = String::new();
    for i in 0..NUM_RECORDS {
        let _ = writeln!(document, "row{i},\"val{i}\",{}", i * 7);
    }
    let bytes = document.as_bytes();
    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).unwrap();
    let mut record = ByteRecord::new();
    let mut emitted = 0_usize;
    for byte in bytes {
        let mut items = reader.push(core::slice::from_ref(byte)).unwrap();
        while items.read_byte_record_into(&mut record).unwrap() {
            emitted += 1;
        }
    }
    let (searched, copied) = reader.boundary_work();
    assert!(searched <= bytes.len() * 2, "{searched} boundary bytes searched");
    assert!(copied <= bytes.len(), "{copied} boundary bytes copied");
    let mut tail = reader.finish().unwrap();
    assert!(!tail.read_byte_record_into(&mut record).unwrap());
    assert_eq!(emitted, NUM_RECORDS);
}

#[test]
fn boundary_work_stays_linear_for_long_record_across_tiny_chunks() {
    const PAYLOAD_LEN: usize = if cfg!(miri) { 257 } else { 128 * 1024 };
    let payload: Vec<u8> = (0..PAYLOAD_LEN).map(|i| b"abcdefghijklmnopqrstuvwxyz"[i % 26]).collect();
    let mut input = Vec::with_capacity(PAYLOAD_LEN + 16);
    input.extend_from_slice(b"head,\"");
    input.extend_from_slice(&payload);
    input.extend_from_slice(b"\",tail\n");

    let mut reader = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None)).unwrap();
    let mut record = ByteRecord::new();
    let mut emitted = 0_usize;
    for chunk in input.chunks(5) {
        let mut items = reader.push(chunk).unwrap();
        while items.read_byte_record_into(&mut record).unwrap() {
            emitted += 1;
        }
    }
    let (searched, copied) = reader.boundary_work();
    assert!(searched <= input.len() * 2, "{searched} boundary bytes searched");
    assert!(copied <= input.len(), "{copied} boundary bytes copied");
    let mut tail = reader.finish().unwrap();
    assert!(!tail.read_byte_record_into(&mut record).unwrap());
    assert_eq!(emitted, 1);
}
