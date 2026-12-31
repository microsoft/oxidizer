// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::*;

#[test]
fn lossy_fields_repair_invalid_bytes_and_enforce_offset_limits() {
    for fields in [0, 1] {
        for len in [1, 2, 3, 4, 5, 6, 7, 8, 15, 16, 17, 31, 32] {
            let mut field = vec![b'a'; len];
            field[len - 1] = 0xff;
            let expected = String::from_utf8_lossy(&field);
            let mut output = Utf8RecordStorage::with_capacity(fields, 0);
            output.push_lossy_field(&field, super::super::MAX_FIELD_OFFSET).unwrap();
            assert_eq!(output.get(0), Some(expected.as_ref()));
            assert!(output.byte_capacity() >= expected.len());
            assert!(output.field_capacity() >= 1);
            if fields == 1 {
                assert_eq!(output.field_capacity(), 1);
            }
        }
    }
    let mut output = Utf8RecordStorage::new();
    let error = output.push_lossy_field(b"\xff", 2).unwrap_err();
    assert_eq!((error.offset(), error.max_offset()), (3, 2));
    assert_eq!(output.len(), 0);
    assert_eq!(output.bytes(), b"");
    assert!(output.byte_capacity() >= "\u{FFFD}".len());
    assert!(output.field_capacity() >= 1);
}

#[test]
fn copy_valid_prefix_ignores_uncommitted_trailing_bytes() {
    let mut source = RecordStorage::new();
    source.append_field(b"alpha");
    source.append_field(b"");
    assert!(source.set_null(1, super::super::MAX_FIELD_OFFSET));
    source.set_location(3..9, 17);
    source.extend_bytes(b"uncommitted");
    let mut output = Utf8RecordStorage::new();
    assert_eq!(output.copy_valid_prefix(&source), None);
    assert_eq!(output.len(), 2);
    assert_eq!(output.get(0), Some("alpha"));
    assert_eq!(output.get(1), Some(""));
    assert_eq!(output.is_null(0), Some(false));
    assert_eq!(output.is_null(1), Some(true));
    assert!(output.null_aware());
    assert_eq!(output.byte_range(), 3..9);
    assert_eq!(output.index(), 17);
    assert_eq!(output.bytes(), b"alpha");
}

#[test]
fn copy_valid_prefix_slow_path_preserves_nulls_and_location_before_invalid_utf8() {
    let mut source = RecordStorage::new();
    source.append_field(b"alpha");
    source.append_field(b"");
    assert!(source.set_null(1, super::super::MAX_FIELD_OFFSET));
    source.append_field(b"\xff");
    source.set_location(11..20, 99);
    let mut output = Utf8RecordStorage::new();
    let error = output.copy_valid_prefix(&source).expect("invalid trailing field");
    assert_eq!(error.0, 2);
    assert_eq!(output.len(), 2);
    assert_eq!(output.get(0), Some("alpha"));
    assert_eq!(output.get(1), Some(""));
    assert_eq!(output.is_null(0), Some(false));
    assert_eq!(output.is_null(1), Some(true));
    assert!(output.null_aware());
    assert_eq!(output.byte_range(), 11..20);
    assert_eq!(output.index(), 99);
}

#[test]
fn copying_a_valid_prefix_preserves_nulls_location_and_reuses_destination_bytes() {
    let mut source = RecordStorage::with_capacity(8, 64);
    source.append_field("é".as_bytes());
    source.append_field(b"");
    assert!(source.set_null(1, super::super::MAX_FIELD_OFFSET));
    source.set_location(7..10, 42);
    let mut output = Utf8RecordStorage::new();
    output.push_field("old", super::super::MAX_FIELD_OFFSET);
    let pointer = output.bytes().as_ptr();
    let byte_capacity = output.byte_capacity();
    assert_eq!(output.copy_valid_prefix(&source), None);
    assert_eq!(output.get(0), Some("é"));
    assert_eq!(output.get(1), Some(""));
    assert_eq!(output.is_null(1), Some(true));
    assert!(output.null_aware());
    assert_eq!(output.byte_range(), 7..10);
    assert_eq!(output.index(), 42);
    assert_eq!(output.field_capacity(), source.field_capacity());
    assert_eq!(output.bytes().as_ptr(), pointer);
    assert_eq!(output.byte_capacity(), byte_capacity);
}

#[test]
fn borrowed_utf8_field_references_preserve_unicode_boundaries_and_report_missing_fields() {
    let fields = ["", "é", "ascii", "", "😀"];
    let mut storage = Utf8RecordStorage::new();
    for field in fields {
        storage.push_field(field, super::super::MAX_FIELD_OFFSET);
    }
    let borrowed = storage.fields_ref();
    for (index, expected) in fields.into_iter().enumerate() {
        assert_eq!(borrowed.get(index), Some(expected));
    }
    for index in [fields.len(), fields.len() + 1, usize::MAX] {
        assert_eq!(borrowed.get(index), None);
    }
}

#[test]
fn valid_lossy_paths_reuse_storage_and_do_not_reserve_repair_space() {
    for field in [b"ascii".as_slice(), "é😀".as_bytes(), &[b'x'; 65]] {
        let mut output = Utf8RecordStorage::with_capacity(1, field.len());
        let capacity = output.storage().byte_capacity();
        output.push_lossy_field(field, super::super::MAX_FIELD_OFFSET).unwrap();
        assert_eq!(output.storage().byte_capacity(), capacity);
        assert_eq!(output.bytes(), field);

        let mut source = RecordStorage::new();
        source.append_field(field);
        let pointer = source.bytes().as_ptr();
        let capacity = source.byte_capacity();
        let converted = Utf8RecordStorage::from_storage_lossy(source, super::super::MAX_FIELD_OFFSET).unwrap();
        assert_eq!(converted.bytes().as_ptr(), pointer);
        assert_eq!(converted.storage().byte_capacity(), capacity);
        assert_eq!(converted.bytes(), field);
    }
}

#[test]
fn certified_ascii_conversion_keeps_fields_and_their_allocation() {
    for lossy in [false, true] {
        let mut source = RecordStorage::new();
        for field in [b"first".as_slice(), b"", b"last"] {
            source.append_field(field);
        }
        // SAFETY: every stored byte is ASCII and every field boundary is valid.
        unsafe { source.certify_ascii() };
        let pointer = source.bytes().as_ptr();
        let capacity = source.byte_capacity();
        let converted = if lossy {
            Utf8RecordStorage::from_storage_lossy(source, super::super::MAX_FIELD_OFFSET).unwrap()
        } else {
            Utf8RecordStorage::try_from_storage(source).unwrap()
        };
        assert_eq!(converted.iter().collect::<Vec<_>>(), ["first", "", "last"]);
        assert_eq!(converted.bytes().as_ptr(), pointer);
        assert_eq!(converted.storage().byte_capacity(), capacity);
    }
}

#[test]
fn replacing_later_utf8_fields_preserves_neighbors_and_iterators_exhaust_on_large_skips() {
    let mut storage = Utf8RecordStorage::new();
    storage.push_field("first", super::super::MAX_FIELD_OFFSET);
    storage.push_field("second", super::super::MAX_FIELD_OFFSET);
    storage.push_field("last", super::super::MAX_FIELD_OFFSET);
    for replacement in ["é", "a longer 😀 replacement", "x"] {
        assert!(storage.set_field(1, replacement, super::super::MAX_FIELD_OFFSET));
        assert_eq!(storage.iter().collect::<Vec<_>>(), ["first", replacement, "last"]);
        for skip in [3, 4, usize::MAX] {
            let mut fields = storage.iter();
            assert_eq!(fields.nth(skip), None);
            assert_eq!(fields.next(), None);
        }
    }
}

#[test]
fn inline_ascii_classification_accepts_every_ascii_byte_at_each_load_width() {
    for len in 0..=65 {
        for byte in 0..=u8::MAX {
            let bytes = vec![byte; len];
            assert_eq!(is_ascii_inline_64(&bytes), len <= 64 && bytes.is_ascii(), "byte={byte} len={len}");
        }
    }
}

#[test]
fn lossy_repair_enforces_the_repaired_byte_limit_at_exact_boundaries() {
    for field in [b"\xff".as_slice(), b"a\xff", b"\xc3\xa9\xff"] {
        let expected = String::from_utf8_lossy(field);
        for limit in [expected.len() - 1, expected.len(), expected.len() + 1] {
            let mut storage = RecordStorage::new();
            storage.append_field(field);
            let result = Utf8RecordStorage::from_storage_lossy(storage, limit);
            if limit < expected.len() {
                let error = result.unwrap_err();
                assert_eq!(
                    (error.offset(), error.max_offset()),
                    (expected.len(), limit),
                    "limit={limit} field={field:?}"
                );
            } else {
                assert_eq!(result.unwrap().get(0), Some(expected.as_ref()));
            }
        }
    }
}

#[test]
fn lossy_repair_preserves_a_trailing_null_at_the_exact_byte_limit_and_the_largest_limit() {
    for limit in [3, 4, usize::MAX] {
        let mut storage = RecordStorage::new();
        storage.append_field(b"\xff");
        storage.append_null_field();
        let repaired = Utf8RecordStorage::from_storage_lossy(storage, limit).unwrap();
        assert_eq!(repaired.iter().collect::<Vec<_>>(), ["\u{fffd}", ""]);
        assert_eq!(repaired.is_null(0), Some(false));
        assert_eq!(repaired.is_null(1), Some(true));
    }
}

#[test]
fn inline_ascii_certification_checks_each_lane_and_rejects_long_inputs() {
    for len in 0..=65 {
        let mut bytes = vec![b'x'; len];
        assert_eq!(is_ascii_inline_64(&bytes), len <= 64);
        for index in 0..len {
            for non_ascii in [0x80, 0xff] {
                bytes[index] = non_ascii;
                assert!(!is_ascii_inline_64(&bytes), "len={len} index={index}");
            }
            bytes[index] = b'x';
        }
    }
}

#[test]
fn utf8_validation_reports_field_relative_errors_and_checks_split_codepoints() {
    for prefix_len in [0, 1, 15, 16, 31, 32, 63, 64, 65] {
        for invalid in [b"\xff".as_slice(), b"\xc3", b"\xe2\x82", b"\xf4\x90\x80\x80"] {
            let mut storage = RecordStorage::new();
            storage.append_field(&vec![b'a'; prefix_len]);
            storage.append_field("é".as_bytes());
            let mut field = b"abc".to_vec();
            field.extend_from_slice(invalid);
            storage.append_field(&field);
            let expected = Utf8RecordError::InvalidField {
                index: 2,
                error: str::from_utf8(&field).expect_err("invalid suffix"),
            };
            assert_eq!(validate_utf8(&storage), Err(expected));
            assert!(!validate_non_ascii_storage_ok(&storage));
            let (returned, error) = Utf8RecordStorage::try_from_storage(storage.clone()).expect_err("invalid field");
            assert_eq!(error, expected);
            assert_eq!(returned, storage);
        }
    }
    for text in ["é", "€", "😀"] {
        for split in 1..text.len() {
            let mut storage = RecordStorage::new();
            storage.append_field(&text.as_bytes()[..split]);
            storage.append_field(&text.as_bytes()[split..]);
            let error = str::from_utf8(&text.as_bytes()[..split]).expect_err("split character");
            assert_eq!(validate_utf8(&storage), Err(Utf8RecordError::InvalidField { index: 0, error }));
            assert!(!validate_non_ascii_storage_ok(&storage));
        }
    }
}

#[test]
fn lossy_repair_preserves_nulls_metadata_and_field_boundaries() {
    let mut storage = RecordStorage::new();
    storage.set_null_aware(true);
    storage.append_field(b"ok");
    storage.append_field(b"a\xffb");
    storage.append_null_field();
    storage.append_field(b"\xf0\x9f");
    storage.append_field(b"\x98\x80");
    storage.set_location(12..47, 9);
    let repaired = Utf8RecordStorage::from_storage_lossy(storage, super::super::MAX_FIELD_OFFSET).unwrap();
    assert_eq!(
        repaired.iter().collect::<Vec<_>>(),
        ["ok", "a\u{fffd}b", "", "\u{fffd}", "\u{fffd}\u{fffd}"]
    );
    assert_eq!(repaired.is_null(2), Some(true));
    assert_eq!(repaired.is_null(1), Some(false));
    assert_eq!(repaired.byte_range(), 12..47);
    assert_eq!(repaired.index(), 9);
    assert!(repaired.null_aware());
}

struct TestCheckedRefill;

impl<'a> CheckedRefill<(&'a [&'a [u8]], bool, bool), usize> for TestCheckedRefill {
    fn refill(self, (fields, accept, certify): (&'a [&'a [u8]], bool, bool), storage: &mut RecordStorage) -> Option<usize> {
        storage.clear();
        for field in fields {
            storage.append_field(field);
        }
        if certify {
            // SAFETY: certification cases below contain only ASCII fields.
            unsafe { storage.certify_ascii() };
        }
        accept.then_some(73)
    }
}

fn check_checked_refill(trait_dispatched: bool) {
    let cases: &[(&[&[u8]], bool, bool, bool)] = &[
        (&[b"ascii", b""], true, true, true),
        (&[b"ascii", b""], true, false, true),
        (&["é".as_bytes(), "😀".as_bytes()], true, false, true),
        (&[b"valid", b"\xff"], true, false, false),
        (&[b"\xc3", b"\xa9"], true, false, false),
        (&[b"partial"], false, false, false),
        (&[b"\xff"], false, false, false),
        (&[], true, false, true),
    ];
    let mut output = Utf8RecordStorage::new();
    for &(fields, accept, certify, success) in cases {
        output.push_field("old", super::super::MAX_FIELD_OFFSET);
        let context = (fields, accept, certify);
        let result = if trait_dispatched {
            output.try_refill_checked_with(context, TestCheckedRefill)
        } else {
            output.try_refill_checked(|storage| TestCheckedRefill.refill(context, storage))
        };
        assert_eq!(result, success.then_some(73));
        if success {
            assert_eq!(output.storage().iter().collect::<Vec<_>>(), fields);
        } else {
            assert!(output.is_empty());
            assert_eq!(output.bytes(), []);
        }
    }
}

#[test]
fn checked_refill_commits_valid_tokens_and_rolls_back_invalid_or_declined_records() {
    check_checked_refill(false);
}

#[test]
fn trait_checked_refill_validates_field_boundaries_and_retains_only_successful_records() {
    check_checked_refill(true);
}

#[test]
fn ascii_refill_requires_both_parser_success_and_ascii_certification() {
    let mut output = Utf8RecordStorage::new();
    for accept in [false, true] {
        for certify in [false, true] {
            output.push_field("old", super::super::MAX_FIELD_OFFSET);
            assert_eq!(
                output.try_refill_ascii(|storage| {
                    storage.clear();
                    storage.append_field(b"new");
                    if certify {
                        // SAFETY: the only stored field is the ASCII string "new".
                        unsafe { storage.certify_ascii() };
                    }
                    accept
                }),
                accept && certify
            );
            if accept && certify {
                assert_eq!(output.iter().collect::<Vec<_>>(), ["new"]);
            } else {
                assert!(output.is_empty());
                assert_eq!(output.bytes(), []);
            }
        }
    }
}

#[test]
fn valid_prefix_copy_stops_at_first_bad_field_and_replaces_previous_contents() {
    let mut output = Utf8RecordStorage::new();
    for invalid_at in 0..=4 {
        let mut source = RecordStorage::new();
        let fields = [b"ascii".as_slice(), "é".as_bytes(), b"", "😀".as_bytes()];
        for (i, bytes) in fields.iter().enumerate() {
            source.append_field(if i == invalid_at { b"a\xff" } else { bytes });
        }
        output.push_field("stale", super::super::MAX_FIELD_OFFSET);
        let result = output.copy_valid_prefix(&source);
        if invalid_at < fields.len() {
            assert_eq!(
                result,
                Some((
                    invalid_at,
                    str::from_utf8(source.get(invalid_at).expect("invalid field exists")).expect_err("invalid field")
                ))
            );
        } else {
            assert_eq!(result, None);
            assert!(output.fields_eq(&source));
        }
        assert_eq!(output.storage().iter().collect::<Vec<_>>(), fields[..invalid_at]);
    }
    let mut same_bytes_different_ends = RecordStorage::new();
    same_bytes_different_ends.append_field("asciié😀".as_bytes());
    assert!(!output.fields_eq(&same_bytes_different_ends));
}

#[test]
fn lossy_field_appends_match_standard_repair_without_merging_adjacent_fields() {
    let mut output = Utf8RecordStorage::new();
    let mut expected = Vec::new();
    for prefix in [0, 1, 15, 16, 31, 32, 63, 64, 65] {
        for suffix in [
            b"".as_slice(),
            "é😀".as_bytes(),
            b"\xffabc\xfe",
            b"\xe2\x82",
            b"\xf0\x90\x80",
            b"\xed\xa0\x80",
            b"\xc3",
            b"\xa9",
        ] {
            let mut field = vec![b'a'; prefix];
            field.extend_from_slice(suffix);
            expected.push(String::from_utf8_lossy(&field).into_owned());
            output.push_lossy_field(&field, super::super::MAX_FIELD_OFFSET).unwrap();
        }
    }
    assert_eq!(output.iter().collect::<Vec<_>>(), expected);
}

#[test]
fn raw_validation_checks_every_field_end_including_empty_and_terminal_fields() {
    for bytes in [b"".as_slice(), b"ascii", "é😀tail".as_bytes(), b"a\xffb"] {
        for split in 0..=bytes.len() {
            let ends = [0, split, bytes.len(), bytes.len()];
            let expected = str::from_utf8(&bytes[..split]).is_ok() && str::from_utf8(&bytes[split..]).is_ok();
            assert_eq!(validate_utf8_fields(bytes, &ends), expected, "bytes={bytes:?} split={split}");
        }
    }
    for len in [63, 64, 65, 129] {
        let bytes = vec![b'a'; len];
        let ends = [0, len, len];
        assert!(validate_utf8_fields(&bytes, &ends));
    }
}

#[test]
fn lossy_appending_enforces_the_repaired_cumulative_offset_at_the_exact_limit() {
    for field in [b"ok".as_slice(), "é".as_bytes(), b"\xff", b"a\xffb", b"\xf0\x90\x80"] {
        let repaired = String::from_utf8_lossy(field);
        let limit = 3 + repaired.len();
        for max_offset in [limit - 1, limit, limit + 1] {
            let mut output = Utf8RecordStorage::new();
            output.push_field("old", super::super::MAX_FIELD_OFFSET);
            let result = output.push_lossy_field(field, max_offset);
            assert_eq!(result.is_ok(), max_offset >= limit, "field={field:?} limit={max_offset}");
            if result.is_ok() {
                assert_eq!(output.iter().collect::<Vec<_>>(), ["old", &repaired]);
            }
        }
    }
}

#[test]
fn utf8_field_comparison_requires_both_identical_bytes_and_identical_boundaries() {
    let mut output = Utf8RecordStorage::new();
    output.push_field("ab", super::super::MAX_FIELD_OFFSET);
    output.push_field("c", super::super::MAX_FIELD_OFFSET);
    for fields in [[b"ab".as_slice(), b"c"], [b"a", b"bc"], [b"ab", b"d"]] {
        let mut other = RecordStorage::new();
        for field in fields {
            other.append_field(field);
        }
        assert_eq!(output.fields_eq(&other), fields == [b"ab".as_slice(), b"c"]);
    }
}
