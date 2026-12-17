// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Boundary tests for consume, split, range, and out-of-line threshold transitions.

use bytesbuf::BytesBuf;

#[test]
fn inline_to_out_of_line_size_steps() {
    for &size in &[1usize, 128, 1008, 1024, 4096, 16_384, 32_768, 65_520, 65_535, 65_536, 131_072] {
        let mut buf = BytesBuf::with_capacity(size);
        assert!(buf.remaining_capacity() >= size, "size {size}");
        buf.put_byte_repeated(0xAB, size);
        let view = buf.into_view();
        assert_eq!(view.len(), size);
        assert_eq!(view.first_slice()[0], 0xAB);
    }
}

#[test]
fn consume_checked_and_split_off_checked_boundaries() {
    let mut buf = BytesBuf::with_capacity(32);
    buf.put_slice(b"0123456789");
    assert!(buf.consume_checked(11).is_none());
    assert!(buf.consume_checked(0).unwrap().is_empty());
    assert_eq!(buf.consume(4), b"0123");
    assert_eq!(buf.consume(6), b"456789");
    assert!(buf.is_empty());

    let rem = buf.remaining_capacity();
    assert!(buf.split_off_remaining_checked(rem + 1).is_none());
    assert_eq!(buf.split_off_remaining(0).remaining_capacity(), 0);
    let rest = buf.split_off_remaining(rem);
    assert_eq!(buf.remaining_capacity(), 0);
    assert_eq!(rest.remaining_capacity(), rem);
}

#[test]
fn memory_guard_outlives_view_and_buffer() {
    let mut buf = BytesBuf::with_capacity(64);
    buf.put_slice(b"guarded");
    let view = buf.into_view();
    let ptr = view.first_slice().as_ptr();
    let guard = view.extend_lifetime();
    drop(view);
    // SAFETY: `guard` pins the backing memory block alive.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, 7) };
    assert_eq!(bytes, b"guarded");
    drop(guard);
}
