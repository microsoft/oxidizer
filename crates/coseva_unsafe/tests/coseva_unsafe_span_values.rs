// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public span iterators yield valid spans and report exact remaining counts.

use coseva_unsafe::span::{Source, Span, SpanStorage};

#[test]
fn span_iterator_yields_exact_spans_and_stays_exhausted() {
    let input = b"ab,,cd";
    let mut storage = SpanStorage::with_capacity(4);
    assert!(storage.begin(input, input.len()));
    assert!(storage.try_push_input_bounded(0..2, false, 8, 8));
    storage.push_null(3);
    assert!(storage.try_push_input_bounded(4..6, false, 8, 8));

    let mut values = storage.iter();
    assert_eq!(values.len(), 3);
    assert_eq!(values.next(), Some(Span::from_valid_range(Source::Input, 0..2, false)));
    assert_eq!(values.len(), 2);
    assert_eq!(values.next(), Some(Span::from_valid_null(Source::Input, 3)));
    assert_eq!(values.len(), 1);
    assert_eq!(values.next(), Some(Span::from_valid_range(Source::Input, 4..6, false)));
    assert_eq!(values.size_hint(), (0, Some(0)));
    assert_eq!(values.next(), None);
    assert_eq!(values.next(), None);
}
