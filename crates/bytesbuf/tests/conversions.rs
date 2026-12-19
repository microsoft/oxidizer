// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Conversions between `BytesView`, `BytesBuf`, `Vec<u8>`, `Box<[u8]>`, `String`, and `bytes::Bytes`.

#![cfg(feature = "bytes")]

use bytes::{Buf, BufMut, Bytes};
use bytesbuf::{BytesBuf, BytesView};

#[test]
fn vec_box_string_and_bytes_zero_copy_conversions() {
    let vec = b"hello vec".to_vec();
    let vec_ptr = vec.as_ptr();
    let v = BytesView::from(vec);
    assert_eq!(v.first_slice().as_ptr(), vec_ptr);
    assert_eq!(v, b"hello vec");

    let boxed: Box<[u8]> = b"hello box".to_vec().into_boxed_slice();
    let box_ptr = boxed.as_ptr();
    let vb = BytesView::from(boxed);
    assert_eq!(vb.first_slice().as_ptr(), box_ptr);
    assert_eq!(vb, b"hello box");

    let s = String::from("hello string");
    let s_ptr = s.as_ptr();
    let vs = BytesView::from(s);
    assert_eq!(vs.first_slice().as_ptr(), s_ptr);
    assert_eq!(vs, b"hello string");

    let b = Bytes::from(b"hello bytes".to_vec());
    let b_ptr = b.as_ptr();
    let v_from_b = BytesView::from(b);
    assert_eq!(v_from_b.first_slice().as_ptr(), b_ptr);
    let back = v_from_b.to_bytes();
    assert_eq!(back.as_ptr(), b_ptr);
    let via_into: Bytes = v_from_b.into();
    assert_eq!(via_into.as_ptr(), b_ptr);
}

#[test]
fn bytes_buf_implements_buf_mut_and_view_implements_buf() {
    let mut buf = BytesBuf::with_capacity(64);
    assert_eq!(BufMut::remaining_mut(&buf), buf.remaining_capacity());
    BufMut::put_u32(&mut buf, 0xCAFE_BABE);
    BufMut::put_slice(&mut buf, b"ok");
    let mut view = buf.into_view();
    assert_eq!(Buf::remaining(&view), 6);
    assert_eq!(Buf::get_u32(&mut view), 0xCAFE_BABE);
    let mut tail = [0u8; 2];
    Buf::copy_to_slice(&mut view, &mut tail);
    assert_eq!(&tail, b"ok");
    assert!(!Buf::has_remaining(&view));
}
