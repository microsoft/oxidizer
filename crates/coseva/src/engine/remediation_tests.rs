// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::error::Location;

#[test]
fn fresh_owned_records_reserve_the_exact_bounded_growth_hint() {
    for (bytes, capacity) in [(0, 0), (1, 17), (16, 32), (63, 79), (64, 80), (68, 85), (128, 160)] {
        let mut output = RecordStorage::new();
        presize_owned(&mut output, (3, bytes));
        assert_eq!(output.byte_capacity(), capacity, "byte hint {bytes}");
        assert!(output.field_capacity() >= 3);
        assert!(output.is_empty());
    }
}

#[test]
fn unterminated_quotes_are_retryable_even_when_their_error_location_is_far_from_the_edge() {
    let error = Error::field(ErrorKind::UnterminatedQuotedField, 2, None).at(Location {
        byte: 3,
        line: 7,
        record: 11,
        field: 2,
    });
    assert!(truncated_by_window(&error, 128, 1));
    let settled = Error::field(ErrorKind::UnexpectedQuote, 2, None).at(error.location());
    assert!(!truncated_by_window(&settled, 128, 1));
    assert!(truncated_by_window(&settled, 4, 1));
    assert!(truncated_by_window(&settled, 8, 5));
    assert!(!truncated_by_window(&settled, 9, 5));
}
