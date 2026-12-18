// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Empty-field appends preserve storage and existing fields.

use coseva_unsafe::storage::RecordStorage;

#[test]
fn zero_empty_fields_preserve_unallocated_and_populated_storage() {
    let mut storage = RecordStorage::new();
    storage.append_empty_fields(0);
    assert!(storage.is_empty());
    assert_eq!(storage.field_capacity(), 0);
    assert_eq!(storage.byte_capacity(), 0);

    storage.append_field(b"retained");
    let field_capacity = storage.field_capacity();
    let byte_capacity = storage.byte_capacity();
    storage.append_empty_fields(0);
    assert_eq!(storage.iter().collect::<Vec<_>>(), [b"retained".as_slice()]);
    assert_eq!(storage.field_capacity(), field_capacity);
    assert_eq!(storage.byte_capacity(), byte_capacity);

    storage.append_empty_fields(2);
    assert_eq!(storage.iter().collect::<Vec<_>>(), [b"retained".as_slice(), b"", b""]);
}
