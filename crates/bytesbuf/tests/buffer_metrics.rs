// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Captures stable metric counts and magnitudes in an isolated executable.

#![cfg(feature = "std")]

use bytesbuf::BytesView;
use nm::Report;

fn metric(name: &str) -> (u64, i64) {
    Report::collect()
        .events()
        .find(|event| event.name().as_ref() == name)
        .map_or((0, 0), |event| (event.count(), event.sum()))
}

#[test]
fn view_metrics_report_exact_counts_and_conversion_paths() {
    let first = BytesView::from(vec![1, 2, 3]);
    let second = BytesView::from(vec![4, 5]);
    let created = metric("bytesbuf_view_created_spans");
    let combined = BytesView::from_views([first.clone(), second]);
    assert_eq!(combined.to_vec(), [1, 2, 3, 4, 5]);
    let actual = metric("bytesbuf_view_created_spans");
    assert_eq!((actual.0 - created.0, actual.1 - created.1), (1, 2));
    #[cfg(feature = "bytes-compat")]
    {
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
}
