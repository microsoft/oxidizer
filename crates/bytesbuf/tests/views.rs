// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `BytesView` creation, zero-copy slicing, `from_static`,
//! `from_owner` (including inline arrays under Miri Tree Borrows), and `std::io::Read`/`BufRead`.

#![cfg(feature = "std")]

use std::io::{BufRead, Read};

use bytesbuf::BytesView;
use static_assertions::assert_impl_all;

assert_impl_all!(BytesView: Clone, Default, Eq, PartialEq, std::hash::Hash, Send, Sync);

#[test]
fn from_static_zero_alloc_and_slice_ops() {
    let view = BytesView::from_static(b"hello static world");
    let clone = view.clone();
    assert_eq!(view, clone);
    assert_eq!(view.range(6..12), b"static");
    assert_eq!(view.range(6..), b"static world");
    assert_eq!(view.range(..5), b"hello");
    assert!(BytesView::from_static(b"").is_empty());
}

#[test]
fn from_owner_with_inline_array_is_tree_borrows_sound() {
    // Inline `[u8; 32]` would dangle if pointer were extracted before heap-boxing!
    let inline = [0x5Au8; 32];
    let view = BytesView::from_owner(inline);
    assert_eq!(view.len(), 32);
    assert_eq!(view, &[0x5Au8; 32]);
    let sub = view.range(4..20);
    drop(view);
    assert_eq!(sub, &[0x5Au8; 16]);
}

#[test]
fn io_read_and_buf_read_across_multiple_spans() {
    let mut view = BytesView::from_views([BytesView::from_static(b"line1\nli"), BytesView::copied_from_slice(b"ne2\nline3")]);

    let mut line = String::new();
    view.read_line(&mut line).unwrap();
    assert_eq!(line, "line1\n");

    line.clear();
    view.read_line(&mut line).unwrap();
    assert_eq!(line, "line2\n");

    let mut rest = Vec::new();
    view.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"line3");
    assert!(view.is_empty());
}

#[test]
fn numeric_getters_across_span_boundaries() {
    let mut view = BytesView::from_views([
        BytesView::from_static(&[0x01, 0x02]),
        BytesView::from_static(&[0x03, 0x04, 0x05]),
        BytesView::from_static(&[0x06, 0x07, 0x08]),
    ]);
    assert_eq!(view.get_u64_be(), 0x0102_0304_0506_0708);
    assert!(view.is_empty());
}

#[test]
fn concat_and_partial_consume() {
    let a = BytesView::copied_from_slice(b"abc");
    let b = BytesView::copied_from_slice(b"def");
    let combined = a.concat(b);
    assert_eq!(a, b"abc");
    assert_eq!(combined, b"abcdef");
    assert_eq!(combined.slices().len(), 2);
}

#[test]
fn debug_formats_static_and_backed_views() {
    let static_view = BytesView::from_static(b"hello");
    assert!(format!("{static_view:?}").contains("Static"));
    assert!(format!("{:?}", static_view.extend_lifetime()).contains("Static"));

    let inline_view = BytesView::copied_from_slice(b"hello");
    assert!(format!("{inline_view:?}").contains("GlobalInline"));

    let mut ool_buf = bytesbuf::BytesBuf::with_capacity_aligned(64, 64);
    ool_buf.put_slice(b"hello");
    let ool_view = ool_buf.into_view();
    assert!(format!("{ool_view:?}").contains("GlobalOutOfLine"));

    let owner_view = BytesView::from_owner(b"hello".to_vec());
    assert!(format!("{owner_view:?}").contains("RawHeader"));
}
