// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! UTF-8 storage preserves complete fields and iterator order.

use coseva_unsafe::storage::{RecordStorage, Utf8RecordStorage};

#[test]
fn field_iterators_skip_count_and_fold_unicode_and_empty_fields_in_order() {
    let expected = ["first", "é", "", "😀", "last"];
    let mut source = RecordStorage::new();
    for field in expected {
        source.append_field(field.as_bytes());
    }
    let storage = Utf8RecordStorage::try_from_storage(source).unwrap();
    let mut fields = storage.iter();
    assert_eq!(fields.nth(1), Some("é"));
    assert_eq!(fields.size_hint(), (3, Some(3)));
    assert_eq!(fields.count(), 3);

    let folded = storage.iter().fold(vec!["prefix"], |mut fields, field| {
        fields.push(field);
        fields
    });
    assert_eq!(folded, ["prefix", "first", "é", "", "😀", "last"]);
}

#[test]
fn copying_a_valid_prefix_ignores_invalid_uncommitted_bytes() {
    for fields in [vec![], vec!["kept", "é"]] {
        let mut source = RecordStorage::new();
        for field in &fields {
            source.append_field(field.as_bytes());
        }
        source.extend_bytes(b"\xff");
        let mut output = Utf8RecordStorage::new();
        assert_eq!(output.copy_valid_prefix(&source), None);
        assert_eq!(output.iter().collect::<Vec<_>>(), fields);
        assert_eq!(output.as_str(), fields.concat());
        assert_eq!(source.bytes().last(), Some(&0xff));
    }
}
