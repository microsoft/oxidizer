// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Byte-content oracles with unequal span boundaries.

use bytesbuf::BytesView;

fn segmented(data: &[u8], width: usize) -> BytesView {
    BytesView::from_views(data.chunks(width).map(|part| BytesView::from(part.to_vec())))
}

#[test]
fn view_equality_checks_every_span_on_both_sides() {
    let data: Vec<u8> = (0..35).collect();
    let left_widths: &[usize] = if cfg!(miri) { &[1, 7, 35] } else { &[1, 3, 7, 35] };
    let right_widths: &[usize] = if cfg!(miri) { &[2, 5, 35] } else { &[1, 2, 5, 35] };
    let changed_indices: &[usize] = if cfg!(miri) { &[0, 1, 6, 7, 17, 34] } else { &[] };
    for &left_width in left_widths {
        for &right_width in right_widths {
            let left = segmented(&data, left_width);
            assert_eq!(left, segmented(&data, right_width));
            if cfg!(miri) {
                for &changed in changed_indices {
                    let mut different = data.clone();
                    different[changed] ^= 0x80;
                    let right = segmented(&different, right_width);
                    assert_ne!(left, right, "{left_width}/{right_width} byte {changed}");
                    assert_ne!(right, left);
                }
            } else {
                for changed in 0..data.len() {
                    let mut different = data.clone();
                    different[changed] ^= 0x80;
                    let right = segmented(&different, right_width);
                    assert_ne!(left, right, "{left_width}/{right_width} byte {changed}");
                    assert_ne!(right, left);
                }
            }
        }
    }
}

#[test]
fn append_nonempty_view_preserves_prefix_and_span_order() {
    let mut left = segmented(b"abcde", 2);
    left.append(segmented(b"FGHIJK", 3));
    assert_eq!(left.len(), 11);
    assert_eq!(left.to_vec(), b"abcdeFGHIJK");
    assert_eq!(
        left.slices().map(<[u8]>::to_vec).collect::<Vec<_>>(),
        [b"ab".to_vec(), b"cd".to_vec(), b"e".to_vec(), b"FGH".to_vec(), b"IJK".to_vec()]
    );
}

#[cfg(feature = "seismograph")]
#[test]
fn append_reidentifies_combined_data_but_transfers_into_empty_buffers() {
    use bytesbuf::BytesBuf;
    use seismograph_io::Buffer;

    let first = BytesView::from(b"abc".to_vec());
    let first_id = first.recording_state().id().unwrap();
    let mut buffer = BytesBuf::new();
    buffer.put_bytes(first);
    assert_eq!(buffer.recording_state().id(), Some(first_id));
    buffer.put_bytes(BytesView::new());
    assert_eq!(buffer.recording_state().id(), Some(first_id));

    let second = BytesView::from(b"defg".to_vec());
    let second_id = second.recording_state().id().unwrap();
    buffer.put_bytes(second);
    let combined = buffer.recording_state();
    assert_ne!(combined.id(), Some(first_id));
    assert_ne!(combined.id(), Some(second_id));
    assert_eq!((combined.len(), combined.span_count()), (7, 2));
    assert_eq!(buffer.recording_state().id(), combined.id());

    let prefix = buffer.consume(3);
    assert_eq!(prefix.to_vec(), b"abc");
    assert_eq!(prefix.recording_state().id(), combined.id());
    assert_eq!(prefix.recording_state().span_count(), 1);
    let tail_id = buffer.recording_state().id();
    assert_ne!(tail_id, combined.id());
    let tail = buffer.consume_all();
    assert_eq!(tail.to_vec(), b"defg");
    assert_eq!(tail.recording_state().id(), tail_id);
    assert_eq!(tail.recording_state().span_count(), 1);

    // Active unfrozen builder reports span_count 0 when empty and 1 once written.
    let mut writable = BytesBuf::with_capacity(64);
    assert_eq!(writable.recording_state().span_count(), 0);
    writable.put_slice(b"active");
    assert_eq!(writable.recording_state().span_count(), 1);
    let writable_id = writable.recording_state().id();
    // Single-builder `into_view()` preserves identity.
    let single_view = writable.into_view();
    assert_eq!(single_view.recording_state().id(), writable_id);

    // Multi-span `into_view()` preserves identity as well.
    let mut multi = BytesBuf::new();
    multi.put_bytes(BytesView::from(b"aa".to_vec()));
    multi.put_bytes(BytesView::from(b"bb".to_vec()));
    let multi_id = multi.recording_state().id();
    let multi_view = multi.into_view();
    assert_eq!(multi_view.recording_state().id(), multi_id);

    // Appending a view onto a non-empty buffer clears the previous identity.
    let mut non_empty = BytesBuf::from_slice(b"first");
    let first_id = non_empty.recording_state().id();
    non_empty.put_bytes(BytesView::from(b"second".to_vec()));
    assert_ne!(non_empty.recording_state().id(), first_id);
}

#[cfg(feature = "seismograph")]
#[test]
fn view_append_distinguishes_transfer_from_combination_identity() {
    use seismograph_io::Buffer;

    let mut left = BytesView::from(b"abc".to_vec());
    let left_id = left.recording_state().id();
    left.append(BytesView::new());
    assert_eq!(left.recording_state().id(), left_id);

    let right = BytesView::from(b"DE".to_vec());
    let right_id = right.recording_state().id();
    left.append(right);
    let combined = left.recording_state();
    assert_ne!(combined.id(), left_id);
    assert_ne!(combined.id(), right_id);
    assert_eq!((combined.len(), combined.span_count()), (5, 2));
    assert_eq!(left.to_vec(), b"abcDE");

    let mut empty = BytesView::new();
    empty.append(left);
    assert_eq!(empty.recording_state().id(), combined.id());
    assert_eq!(empty.to_vec(), b"abcDE");
}

#[test]
fn inclusive_reversed_ranges_return_none() {
    use std::ops::Bound::{Excluded, Included};
    let view = segmented(b"abcdef", 2);
    assert!(view.range_checked((Included(4), Included(1))).is_none());
    assert!(view.range_checked((Excluded(5), Included(2))).is_none());
}

#[test]
fn zero_advance_requires_no_writable_span() {
    let mut buffer = bytesbuf::BytesBuf::new();
    // SAFETY: Advancing zero bytes accesses no storage and initializes no bytes.
    unsafe { buffer.advance(0) };
    assert_eq!((buffer.len(), buffer.remaining_capacity()), (0, 0));
    buffer.put_bytes(BytesView::from(b"frozen".to_vec()));
    // SAFETY: The zero count accesses no memory even though all storage is frozen.
    unsafe { buffer.advance(0) };
    assert_eq!(buffer.peek().to_vec(), b"frozen");
    assert_eq!(buffer.remaining_capacity(), 0);
}

#[test]
fn every_range_matches_contiguous_bytes_across_unequal_spans() {
    let data: Vec<u8> = (0..19).collect();
    let widths: &[usize] = if cfg!(miri) { &[1, 5, 19] } else { &[1, 2, 5, 19] };
    let bounds: &[usize] = if cfg!(miri) { &[0, 1, 4, 5, 6, 10, 18, 19, 20] } else { &[] };
    for &width in widths {
        let view = segmented(&data, width);
        if cfg!(miri) {
            for &start in bounds {
                for &end in bounds {
                    let expected = data.get(start..end).map(<[u8]>::to_vec);
                    assert_eq!(
                        view.range_checked(start..end).map(|range| range.to_vec()),
                        expected,
                        "width {width}, {start}..{end}"
                    );
                }
            }
        } else {
            for start in 0..=20 {
                for end in 0..=20 {
                    let expected = data.get(start..end).map(<[u8]>::to_vec);
                    assert_eq!(
                        view.range_checked(start..end).map(|range| range.to_vec()),
                        expected,
                        "width {width}, {start}..{end}"
                    );
                }
            }
        }
    }
}

#[test]
fn spare_split_writes_disjoint_tail_bytes() {
    let mut buffer = bytesbuf::BytesBuf::with_capacity(64);
    buffer.put_slice(b"ABC");
    let total_spare = buffer.remaining_capacity();
    let spare_start = buffer.first_unfilled_slice().as_ptr().addr();
    let split_len = total_spare - 5;
    let mut tail = buffer.split_off_remaining(split_len);
    assert_eq!((buffer.len(), buffer.remaining_capacity()), (3, 5));
    assert_eq!((tail.len(), tail.remaining_capacity()), (0, split_len));
    assert_eq!(tail.first_unfilled_slice().as_ptr().addr(), spare_start + 5);
    tail.put_byte_repeated(0x71, split_len);
    buffer.put_slice(b"defgh");
    assert_eq!(buffer.peek().to_vec(), b"ABCdefgh");
    assert_eq!(tail.peek().to_vec(), vec![0x71; split_len]);
}

#[cfg(feature = "bytes")]
#[test]
fn bytes_buf_copy_preserves_tail_and_empty_destination() {
    for width in [1, 3, 8] {
        let mut view = segmented(b"abcdefgh", width);
        bytes::Buf::copy_to_slice(&mut view, &mut []);
        assert_eq!(view.to_vec(), b"abcdefgh");
        let mut prefix = [0xff; 5];
        bytes::Buf::copy_to_slice(&mut view, &mut prefix);
        assert_eq!(&prefix, b"abcde");
        assert_eq!(view.to_vec(), b"fgh");
    }
}

#[cfg(feature = "bytes")]
#[test]
fn vectored_chunks_fill_exactly_the_available_output_slots() {
    for width in [1, 2, 5] {
        let view = segmented(b"abcdefghij", width);
        let chunks: Vec<_> = b"abcdefghij".chunks(width).collect();
        for capacity in 0..=12 {
            let mut output = vec![std::io::IoSlice::new(b"untouched"); capacity];
            let count = bytes::Buf::chunks_vectored(&view, &mut output);
            assert_eq!(count, capacity.min(chunks.len()));
            for index in 0..count {
                assert_eq!(&*output[index], chunks[index]);
            }
            for slot in &output[count..] {
                assert_eq!(&**slot, b"untouched");
            }
            assert_eq!(view.to_vec(), b"abcdefghij");
        }
    }
}
