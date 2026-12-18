// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public span iterators reject invalid ranges before they can be resolved.

use coseva_unsafe::span::{ResolvedSpanValues, Span};

#[test]
#[should_panic(expected = "span range 1..0 is inverted")]
fn inverted_public_endpoints_cannot_produce_a_span() {
    let _ = ResolvedSpanValues::Plain {
        ends: &[0, 0],
        nulls: 0,
        index: 0,
    }
    .next();
}

#[test]
#[should_panic(expected = "ends past the packed offset width")]
fn public_endpoints_must_fit_the_packed_span() {
    let _ = ResolvedSpanValues::Plain {
        ends: &[usize::MAX, Span::MAX_OFFSET + 1],
        nulls: 0,
        index: 0,
    }
    .next();
}

#[test]
fn empty_or_exhausted_public_iterators_stay_exhausted() {
    for ends in [&[][..], &[0][..], &[0, 1][..]] {
        for index in [ends.len(), usize::MAX] {
            let mut values = ResolvedSpanValues::Plain { ends, nulls: 0, index };
            assert_eq!(values.size_hint(), (0, Some(0)));
            assert_eq!(values.next(), None);
            assert_eq!(values.next(), None);
        }
    }
}
