// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Captures Bytes conversion metrics in an isolated executable.

use bytesbuf::BytesView;
use nm::Report;

fn metric(name: &str) -> (u64, i64) {
    Report::collect()
        .events()
        .find(|event| event.name().as_ref() == name)
        .map_or((0, 0), |event| (event.count(), event.sum()))
}

#[test]
fn to_bytes_metrics_report_shared_and_copied_conversion_paths() {
    let first = BytesView::from(vec![1, 2, 3]);
    let combined = BytesView::from_views([first.clone(), BytesView::from(vec![4, 5])]);
    let shared = metric("bytesbuf_view_to_bytes_shared");
    let copied = metric("bytesbuf_view_to_bytes_copied");

    assert!(BytesView::new().to_bytes().is_empty());
    let bytes = first.to_bytes();
    assert_eq!(bytes.as_ref(), [1, 2, 3]);
    assert_eq!(bytes.as_ptr(), first.first_slice().as_ptr());
    assert_eq!(combined.to_bytes().as_ref(), [1, 2, 3, 4, 5]);

    let actual = metric("bytesbuf_view_to_bytes_shared");
    assert_eq!((actual.0 - shared.0, actual.1 - shared.1), (2, 3));
    let actual = metric("bytesbuf_view_to_bytes_copied");
    assert_eq!((actual.0 - copied.0, actual.1 - copied.1), (1, 5));
}
