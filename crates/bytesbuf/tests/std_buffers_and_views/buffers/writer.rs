// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests behavior through the public API.

use std::io::Write;

use bytesbuf::BytesBuf;
use bytesbuf::mem::Memory;

use crate::MEMORY;

fn _can_use_in_dyn_traits(mem: &dyn Memory) {
    let _ = BytesBuf::new().into_writer(mem);
}

#[test]
fn smoke_test_write_and_verify_data() {
    let test_data = b"Hello, world! This is a test.";

    let memory = &*MEMORY;
    let builder = memory.reserve(100);

    let mut write_adapter = builder.into_writer(memory);

    // no-op
    write_adapter.flush().unwrap();

    let bytes_written = write_adapter.write(test_data).expect("write should succeed");
    assert_eq!(bytes_written, test_data.len());

    let mut builder = write_adapter.into_inner();
    let data = builder.consume_all();
    assert_eq!(data, test_data.as_slice());
}

#[test]
fn existing_content_is_preserved() {
    let memory = &*MEMORY;
    let mut builder = memory.reserve(100);

    // Add some initial content to the builder
    let initial_data = b"Initial content";
    builder.put_slice(initial_data.as_slice());

    let mut write_adapter = builder.into_writer(memory);

    let additional_data = b" - Additional data";
    let bytes_written = write_adapter.write(additional_data).expect("write should succeed");
    assert_eq!(bytes_written, additional_data.len());

    let mut builder = write_adapter.into_inner();
    // Verify both initial and additional data are present
    let data = builder.consume_all();
    let expected = b"Initial content - Additional data";
    assert_eq!(data, expected.as_slice());
}

#[test]
fn sufficient_capacity_not_extended() {
    let test_data = b"Small data"; // Much smaller than 100 bytes

    let memory = &*MEMORY;
    let builder = memory.reserve(100);

    let initial_capacity = builder.capacity();
    assert!(initial_capacity >= 100);

    let mut write_adapter = builder.into_writer(memory);

    // Write data that fits within existing capacity
    let bytes_written = write_adapter.write(test_data).expect("write should succeed");
    assert_eq!(bytes_written, test_data.len());

    let mut builder = write_adapter.into_inner();

    // Verify capacity hasn't changed (no new allocation needed)
    assert_eq!(builder.capacity(), initial_capacity);

    // Verify the data is there
    let data = builder.consume_all();
    assert_eq!(data, test_data.as_slice());
}

#[test]
fn empty_buffer_small_write_grows_and_preserves_data() {
    let memory = &*MEMORY;
    let buf = BytesBuf::new();
    assert_eq!(buf.capacity(), 0);

    let mut writer = buf.into_writer(memory);
    writer.write_all(b"hello").unwrap();

    let mut buf = writer.into_inner();
    assert!(buf.capacity() >= b"hello".len());
    assert_eq!(buf.consume_all(), b"hello".as_slice());
}

#[test]
fn empty_buffer_large_write_grows_and_preserves_data() {
    let memory = &*MEMORY;
    let buf = BytesBuf::new();

    let payload = vec![7u8; 8193];

    let mut writer = buf.into_writer(memory);
    writer.write_all(&payload).unwrap();

    let mut buf = writer.into_inner();
    assert!(buf.capacity() >= payload.len());
    assert_eq!(buf.consume_all(), payload.as_slice());
}

#[test]
fn non_empty_buffer_grows_and_preserves_existing_data() {
    let memory = &*MEMORY;
    let mut buf = memory.reserve(16);
    let initial_len = buf.capacity();
    buf.put_byte_repeated(1, initial_len);
    assert_eq!(buf.remaining_capacity(), 0);
    assert!(buf.capacity() > 0);

    let mut writer = buf.into_writer(memory);
    writer.write_all(b"more data").unwrap();

    let mut buf = writer.into_inner();
    let mut expected = vec![1; initial_len];
    expected.extend_from_slice(b"more data");
    assert!(buf.capacity() >= expected.len());
    assert_eq!(buf.consume_all(), expected.as_slice());
}
