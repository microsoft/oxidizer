// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests behavior through the public API.

use bytes::Bytes;
use bytesbuf::BytesView;

#[test]
fn test_bytes_to_view() {
    let bytes = Bytes::from_static(b"Hello, world!");

    let bytes_data_ptr = bytes.as_ptr();

    let view: BytesView = bytes.into();

    assert_eq!(view.len(), 13);
    assert_eq!(view, b"Hello, world!");

    // We expect this to be zero-copy - Bytes to BytesView always is.
    assert_eq!(view.first_slice().as_ptr(), bytes_data_ptr);
}

#[test]
fn zero_sized_bytes() {
    let bytes = Bytes::new();
    let view: BytesView = bytes.into();

    assert_eq!(view.len(), 0);
    assert!(view.is_empty());
}
