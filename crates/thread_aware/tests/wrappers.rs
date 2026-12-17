// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use thread_aware::unaware;

#[test]
fn unaware_constructs_an_unaware_wrapper() {
    assert_eq!(unaware(100).into_inner(), 100);
    assert_eq!(unaware(vec![1, 2, 3]).into_inner(), vec![1, 2, 3]);
}

#[test]
fn unaware_exposes_the_value_for_shared_and_exclusive_access() {
    let mut value = unaware(vec![1, 2, 3]);

    assert_eq!(value.len(), 3);
    assert_eq!(value[0], 1);

    value.push(4);
    assert_eq!(value.len(), 4);
    assert_eq!(value[3], 4);
}
