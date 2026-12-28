// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests arena-backed vector growth and mutation.

use multitude::Arena;

#[test]
fn growth_preserves_values_across_oversized_buffers() {
    let arena = Arena::builder().max_normal_alloc(4096).build();
    let mut values = arena.alloc_vec::<u64>();

    values.extend(0..1024);

    assert_eq!(values.as_slice(), (0..1024).collect::<std::vec::Vec<_>>());
}

#[test]
fn dropping_splice_completes_replacement_after_growth() {
    let arena = Arena::builder().max_normal_alloc(4096).build();
    let mut values = arena.alloc_vec_with_capacity::<u32>(2);
    values.extend([1, 2, 3, 4]);

    drop(values.splice(1..3, 10..1110));

    assert_eq!(values.len(), 1102);
    assert_eq!(&values[..2], &[1, 10]);
    assert_eq!(&values[values.len() - 2..], &[1109, 4]);
}

#[test]
fn splice_reserves_replacement_lower_bound_within_tight_budget() {
    // The first push-only growth fits in the budget, but the next does not.
    // Reserving the iterator's exact lower bound uses one smaller request.
    let arena = Arena::builder().byte_budget(512).build();
    let mut values = arena.alloc_vec_with_capacity::<u8>(128);
    values.extend([1, 2, 3, 4]);
    let replacements = vec![7; 256];
    let replacements = replacements.iter().copied();
    assert_eq!(replacements.size_hint().0, 256);

    drop(values.splice(1..3, replacements));

    let mut expected = std::vec::Vec::with_capacity(258);
    expected.push(1);
    expected.extend([7; 256]);
    expected.push(4);
    assert_eq!(values.as_slice(), expected);
}
