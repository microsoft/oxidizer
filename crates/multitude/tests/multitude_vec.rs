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
