// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Standard I/O conversion behavior.

use std::io::IoSlice;

use bytes::{Buf, Bytes};
use bytesbuf::BytesView;

#[test]
fn chunks_vectored_preserves_segment_boundaries() {
    let mut bytes = BytesView::from_views([
        Bytes::from_static(&[0x44; 25]).into(),
        Bytes::from_static(&[0x44; 25]).into(),
        Bytes::from_static(&[0x44; 25]).into(),
        Bytes::from_static(&[0x44; 25]).into(),
    ]);
    Buf::advance(&mut bytes, 20);
    Buf::advance(&mut bytes, 5);
    Buf::advance(&mut bytes, 5);
    let mut io_slices = [IoSlice::new(&[]); 4];

    let count = Buf::chunks_vectored(&bytes, &mut io_slices);

    assert_eq!(count, 3);
    assert_eq!(&*io_slices[0], &[0x44; 20]);
    assert_eq!(&*io_slices[1], &[0x44; 25]);
    assert_eq!(&*io_slices[2], &[0x44; 25]);
}

#[test]
fn chunks_vectored_accepts_an_empty_destination() {
    let bytes = BytesView::from(vec![0x44; 25]);

    assert_eq!(Buf::chunks_vectored(&bytes, &mut []), 0);
}
