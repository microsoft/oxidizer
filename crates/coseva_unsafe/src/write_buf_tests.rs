// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::WriteBuf;

#[test]
fn reserved_headers_do_not_expose_uninitialized_bytes() {
    for gap in 0..=8 {
        let expected = [b'h'; 16];
        WriteBuf::<16>::with_stack(gap, |buffer| {
            assert_eq!(buffer.as_slice(), []);
            buffer.push(b'a');
            buffer.extend_from_slice(b"bc");
            assert_eq!(buffer.as_slice(), b"abc");
            assert_eq!(buffer.remaining(), 13 - gap);
            buffer.fill_prefix(&expected[..gap]);
            assert_eq!(&buffer.as_slice()[..gap], &expected[..gap]);
            assert_eq!(&buffer.as_slice()[gap..], b"abc");
            buffer.extend_from_slice(&expected[..buffer.remaining()]);
            assert_eq!(buffer.as_slice().len(), 16);
            buffer.extend_from_slice(b"");
            buffer.clear();
            buffer.push(b'z');
            assert_eq!(buffer.as_slice(), b"z");
        });
    }
}

#[test]
fn full_prefix_gap_can_be_filled_without_payload() {
    let mut buffer = WriteBuf::<3>::with_prefix_gap(3);
    assert_eq!(buffer.as_slice(), []);
    buffer.fill_prefix(b"hdr");
    assert_eq!(buffer.as_slice(), b"hdr");
    let mut empty = WriteBuf::<0>::default();
    empty.extend_from_slice(b"");
    empty.fill_prefix(b"");
    assert_eq!(empty.as_slice(), b"");
}

#[test]
#[should_panic(expected = "WriteBuf overflow")]
fn pushing_past_capacity_panics() {
    let mut buffer = WriteBuf::<1>::new();
    buffer.push(b'a');
    buffer.push(b'b');
}

#[test]
#[should_panic(expected = "WriteBuf overflow")]
fn extending_past_remaining_capacity_panics() {
    let mut buffer = WriteBuf::<3>::with_prefix_gap(2);
    buffer.extend_from_slice(b"ab");
}

#[test]
#[should_panic(expected = "prefix length must match reserved gap")]
fn prefix_must_fill_the_whole_gap() {
    WriteBuf::<4>::with_prefix_gap(2).fill_prefix(b"x");
}

#[test]
fn debug_reports_reserved_gap_and_initialized_payload_without_reading_the_gap() {
    let mut buffer = WriteBuf::<11>::with_prefix_gap(3);
    buffer.extend_from_slice(b"ab");
    assert_eq!(alloc::format!("{buffer:?}"), "WriteBuf { start: 3, len: 5, capacity: 11, .. }");
    buffer.fill_prefix(b"hdr");
    assert_eq!(alloc::format!("{buffer:?}"), "WriteBuf { start: 0, len: 5, capacity: 11, .. }");
}
