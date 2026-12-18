// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Record and field-conversion integration tests.
//!
//! These tests cover `TextRecord`, `ByteRecord`, `Record`, the `conversion` and
//! `convert` field encode/decode plumbing, `config`, and `field_ends`.

use std::collections::HashSet;
use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr};

use coseva::config::{FormatOptions, Headers, ParseOptions, Whitespace};
use coseva::encoding::{ByteRecordRef, CollectVisitor, CsvDecode, DecodeField, DecodeRecord, EncodeField, EncodeVisitor, MappedRecord};
use coseva::stream::adapters::SliceReader;
use coseva::{ByteRecord, Error, ErrorKind, FromBytes, TextRecord};

mod common;

use common::unheaded;

#[test]
fn reused_text_records_advance_the_slice_cursor_without_borrowed_views() {
    let fields = ["a".repeat(256), "b".repeat(256), "c".repeat(256)];
    let mut input = String::new();
    for field in &fields {
        input.push_str(field);
        input.push_str(",tail\n");
    }
    let mut reader = unheaded(&input);
    let mut record = TextRecord::new();
    let mut start = 0;
    for (index, field) in fields.iter().enumerate() {
        let end = start + field.len() + b",tail\n".len();
        let mut line = reader.next_line().unwrap().unwrap();
        line.read_text_record_into(&mut record).unwrap();
        assert_eq!(record.iter().collect::<Vec<_>>(), [field.as_str(), "tail"]);
        assert_eq!(record.byte_range(), start..end);
        assert_eq!(record.index(), u64::try_from(index).unwrap());
        start = end;
    }
    assert!(reader.next_line().unwrap().is_none());
}

#[test]
fn malformed_slice_headers_propagate_discovery_errors_through_header_indices() {
    let input = b"\"unterminated\n";
    let mut baseline = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new()).unwrap();
    let expected = baseline.next_line().unwrap_err();
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new()).unwrap();
    let error = reader.header_indices(b"name").unwrap_err();
    assert_eq!(error.kind(), expected.kind());
    assert_eq!(error.location(), expected.location());
    assert_eq!(reader.header_indices(b"name").unwrap_err().kind(), expected.kind());
    assert_eq!(reader.next_line().unwrap_err().kind(), expected.kind());
}

#[test]
fn borrowed_record_equality_and_hash_distinguish_contents_boundaries_and_partial_nulls() {
    use std::hash::{DefaultHasher, Hash, Hasher};

    fn hash(value: &impl Hash) -> u64 {
        let mut state = DefaultHasher::new();
        value.hash(&mut state);
        state.finish()
    }

    let rows = [b"a,b\n".as_slice(), b"a,c\n", b"ab,\n", b",ab\n", b"\"\",\n", b",\"\"\n", b",\n"];
    let format = FormatOptions::POSTGRES_COPY_CSV;
    for (i, &left) in rows.iter().enumerate() {
        for (j, &right) in rows.iter().enumerate() {
            let mut first = SliceReader::with_options(left, format, ParseOptions::new().headers(Headers::None)).expect("format");
            let mut second = SliceReader::with_options(right, format, ParseOptions::new().headers(Headers::None)).expect("format");
            let mut first_line = first.next_line().expect("parse").expect("row");
            let mut second_line = second.next_line().expect("parse").expect("row");
            let first_record = first_line.record().expect("fields");
            let second_record = second_line.record().expect("fields");
            assert_eq!(first_record == second_record, i == j);
            assert_eq!(hash(&first_record) == hash(&second_record), i == j);
        }
    }
}

#[test]
fn field_count_error_hashes_include_both_expected_and_actual_widths() {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut hashes = HashSet::new();
    for expected in [1, 2, 9] {
        for actual in [0, 3, 10] {
            let kind = ErrorKind::FieldCountMismatch { expected, actual };
            let mut state = DefaultHasher::new();
            kind.hash(&mut state);
            assert!(hashes.insert(state.finish()), "{kind}");
        }
    }
}

#[test]
fn decoding_into_an_option_preserves_the_difference_between_empty_and_null() {
    let mut legacy = ByteRecord::new();
    legacy.push_field(b"value");
    let mut nullable = ByteRecord::new();
    nullable.push_null();
    assert!(nullable.set_field(0, b"value"));
    let mut empty = ByteRecord::new();
    empty.push_null();
    assert!(empty.set_field(0, b""));
    let mut null = ByteRecord::new();
    null.push_null();
    for (record, index, expected) in [
        (&legacy, 0, Some("value")),
        (&nullable, 0, Some("value")),
        (&empty, 0, Some("")),
        (&null, 0, None),
        (&nullable, 1, None),
    ] {
        let mut output = Some(String::from("stale"));
        output
            .decode_field_into_from_record(&ByteRecordRef::new(record), index, "value")
            .expect("decode option");
        assert_eq!(output.as_deref(), expected);
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

// ══════════════════════════════════════════════════════════════════════════════
// TextRecord
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn owned_utf8_conversion_reuses_valid_byte_storage() {
    let mut bytes = ByteRecord::new();
    bytes.push_field("alpha");
    bytes.push_field("beta");
    bytes.set_location(11..22, 7);
    let allocation = bytes.as_slice().as_ptr();

    let strings = TextRecord::try_from(bytes).expect("fields are valid UTF-8");
    assert_eq!(strings.as_slice().as_ptr(), allocation);
    assert_eq!(strings.range(1), Some(5..9));
    assert_eq!(strings.byte_range(), 11..22);
    assert_eq!(strings.index(), 7);
}

#[test]
fn lossy_conversion_respects_field_boundaries_and_metadata() {
    let mut bytes = ByteRecord::new();
    bytes.push_field([0xC2]);
    bytes.push_field([0xA2]);
    bytes.set_location(3..9, 4);

    let strings = TextRecord::from_byte_record_lossy(bytes);
    assert_eq!(strings.iter().collect::<Vec<_>>(), ["�", "�"]);
    assert_eq!(strings.byte_range(), 3..9);
    assert_eq!(strings.index(), 4);
    assert_eq!(&strings.as_slice()[strings.range(1).expect("second field")], "�");
}

#[test]
fn string_record_push_null_and_set_null_round_trip() {
    let mut record = TextRecord::new();
    record.push_field("alpha");
    record.push_null();

    assert_eq!(record.is_null(0), Some(false));
    assert_eq!(record.is_null(1), Some(true));
    assert_eq!(record.get(1), Some(""));

    assert!(record.set_null(0));
    assert_eq!(record.is_null(0), Some(true));
    assert_eq!(record.get(0), Some(""));
}

#[test]
fn string_record_to_byte_record_preserves_null_flags() {
    let mut record = TextRecord::new();
    record.push_field("alpha");
    record.push_null();
    record.push_field("beta");

    let bytes = record.to_byte_record();
    assert_eq!(bytes.len(), 3);
    assert_eq!(bytes.is_null(0), Some(false));
    assert_eq!(bytes.is_null(1), Some(true));
    assert_eq!(bytes.is_null(2), Some(false));
    assert_eq!(bytes.get(0), Some(b"alpha".as_slice()));
    assert_eq!(bytes.get(2), Some(b"beta".as_slice()));
}

#[test]
fn owned_text_record_moves_into_a_byte_record_without_copying() {
    let long = "alpha".repeat(1024);
    let mut text = TextRecord::new();
    text.push_field(&long);
    text.push_null();
    text.push_field("beta");
    text.set_location(11..22, 7);
    let allocation = text.as_slice().as_ptr();

    let bytes = ByteRecord::from(text);
    assert_eq!(bytes.as_slice().as_ptr(), allocation);
    assert_eq!(bytes.len(), 3);
    assert_eq!(bytes.get(0), Some(long.as_bytes()));
    assert_eq!(bytes.is_null(0), Some(false));
    assert_eq!(bytes.is_null(1), Some(true));
    assert_eq!(bytes.get(2), Some(b"beta".as_slice()));
    assert_eq!(bytes.byte_range(), 11..22);
    assert_eq!(bytes.index(), 7);
}

#[test]
fn borrowed_record_copies_into_a_byte_record_with_its_position() -> Result<(), Box<dyn StdError>> {
    let mut parser = unheaded(
        b"skip
alpha,\"be\"\"ta\"\n",
    );
    let _ = parser.next_line()?.expect("first line");
    let mut line = parser.next_line()?.expect("second line");
    let record = line.record()?;

    let bytes = ByteRecord::from(&record);
    assert_eq!(bytes.iter().collect::<Vec<_>>(), [b"alpha".as_slice(), b"be\"ta".as_slice()]);
    assert_eq!(bytes.byte_range(), record.byte_range());
    assert_eq!(bytes.index(), 1);
    Ok(())
}

#[test]
fn failed_owned_utf8_conversion_hands_back_the_unchanged_input() {
    let mut bytes = ByteRecord::new();
    bytes.push_field("alpha");
    bytes.push_null();
    bytes.push_field(b"Bost\xffn");
    bytes.set_location(11..22, 7);
    let original = bytes.clone();
    let allocation = bytes.as_slice().as_ptr();

    let (returned, error) = TextRecord::from_byte_record(bytes).expect_err("not UTF-8");
    assert_eq!(returned, original);
    assert_eq!(returned.as_slice().as_ptr(), allocation);
    assert_eq!(returned.is_null(1), Some(true));
    assert_eq!(returned.byte_range(), 11..22);
    assert_eq!(returned.index(), 7);
    assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)));
    assert_eq!(error.location().field, 2);

    let valid = ByteRecord::from(vec![b"alpha".to_vec()]);
    let text = TextRecord::from_byte_record(valid).expect("valid UTF-8");
    assert_eq!(text.get(0), Some("alpha"));
}

#[test]
fn string_record_from_byte_record_lossy_preserves_null_flags() {
    let mut bytes = ByteRecord::new();
    bytes.push_field("alpha");
    bytes.push_null();

    let strings = TextRecord::from_byte_record_lossy(bytes);
    assert_eq!(strings.is_null(0), Some(false));
    assert_eq!(strings.is_null(1), Some(true));
    assert_eq!(strings.get(1), Some(""));
}

#[test]
fn string_record_parse_treats_null_as_none() {
    let mut record = TextRecord::new();
    record.push_field("42");
    record.push_null();
    record.push_field("");

    assert_eq!(record.parse::<u32>(0).expect("valid numeric field"), Some(42));
    assert_eq!(record.parse::<u32>(1).expect("NULL field"), None);
    record.parse::<u32>(2).expect_err("empty numeric field should fail");
    assert_eq!(record.parse::<u32>(3).expect("absent field"), None);
}

#[test]
fn text_record_eq_compares_field_content_not_metadata() {
    let mut a = TextRecord::new();
    a.push_field("x");
    a.push_field("y");
    let mut b = TextRecord::new();
    b.push_field("x");
    b.push_field("y");
    b.set_location(0..10, 5);
    assert_eq!(a, b);
    let mut c = TextRecord::new();
    c.push_field("x");
    c.push_field("z");
    assert_ne!(a, c);
}

#[test]
fn text_record_hash_is_equal_for_equal_records() {
    let mut a = TextRecord::new();
    a.push_field("hello");
    let mut b = TextRecord::new();
    b.push_field("hello");
    let mut set = HashSet::new();
    set.insert(a);
    assert!(set.contains(&b));
}

#[test]
fn byte_records_with_identical_fields_are_equal_across_parse_routes() -> Result<(), Box<dyn StdError>> {
    // Two identical NULL-free records. The first is viewed borrowed before it
    // is taken owned, so it is materialized from the existing spans; the second
    // is taken owned directly, so the plain kernel marks NULLs in a pass over
    // the finished record. The two routes set the record-level bookkeeping flag
    // by different rules, and neither record holds a NULL.
    let input = b"a,b\na,b\n";
    let opts = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(input, FormatOptions::POSTGRES_COPY_CSV, opts)?;

    let mut viewed_first = ByteRecord::new();
    let mut line = parser.next_line()?.expect("first record");
    let borrowed = line.record()?;
    assert_eq!(borrowed.get(0), Some(&b"a"[..]));
    line.read_byte_record_into(&mut viewed_first)?;

    let mut taken_owned = ByteRecord::new();
    let mut line = parser.next_line()?.expect("second record");
    line.read_byte_record_into(&mut taken_owned)?;

    assert_eq!(viewed_first.as_slice(), taken_owned.as_slice());
    assert_eq!(viewed_first.len(), taken_owned.len());
    assert_eq!(viewed_first.is_null(0), taken_owned.is_null(0));
    assert_eq!(viewed_first, taken_owned);

    let mut set = HashSet::new();
    set.insert(viewed_first);
    assert!(set.contains(&taken_owned), "records that compare equal must hash equally");
    Ok(())
}

#[test]
fn text_record_is_empty_true_before_any_field() {
    let empty = TextRecord::new();
    assert!(empty.is_empty());
    let mut nonempty = TextRecord::new();
    nonempty.push_field("a");
    assert!(!nonempty.is_empty());
}

#[test]
fn text_record_range_returns_byte_offsets_of_fields() {
    let mut record = TextRecord::new();
    record.push_field("ab");
    record.push_field("cde");
    assert_eq!(record.range(0), Some(0..2));
    assert_eq!(record.range(1), Some(2..5));
    assert_eq!(record.range(99), None);
}

#[test]
fn text_record_get_bytes_returns_utf8_as_byte_slice() {
    let mut record = TextRecord::new();
    record.push_field("hello");
    assert_eq!(record.get_bytes(0), Some(b"hello".as_slice()));
    assert_eq!(record.get_bytes(1), None);
}

#[test]
fn text_record_set_field_returns_false_for_out_of_bounds_index() {
    let mut record = TextRecord::new();
    record.push_field("a");
    assert!(!record.set_field(5, "x"));
}

#[test]
fn text_record_set_field_replaces_with_longer_value() {
    let mut record = TextRecord::new();
    record.push_field("hi");
    record.push_field("world");
    assert!(record.set_field(0, "longer_replacement"));
    assert_eq!(record.get(0), Some("longer_replacement"));
    assert_eq!(record.get(1), Some("world"));
}

#[test]
fn text_record_set_field_replaces_with_shorter_value() {
    let mut record = TextRecord::new();
    record.push_field("long_field_value");
    record.push_field("second");
    assert!(record.set_field(0, "x"));
    assert_eq!(record.get(0), Some("x"));
    assert_eq!(record.get(1), Some("second"));
}

#[test]
fn text_record_set_field_on_second_field_uses_previous_end_offset() {
    let mut record = TextRecord::new();
    record.push_field("alpha");
    record.push_field("beta");
    assert!(record.set_field(1, "z"));
    assert_eq!(record.get(0), Some("alpha"));
    assert_eq!(record.get(1), Some("z"));
}

#[test]
fn text_record_set_null_returns_false_for_out_of_bounds_index() {
    let mut record = TextRecord::new();
    record.push_field("a");
    assert!(!record.set_null(5));
}

#[test]
fn text_record_truncate_removes_trailing_fields() {
    let mut record = TextRecord::new();
    record.push_field("a");
    record.push_field("b");
    record.push_field("c");
    record.truncate(1);
    assert_eq!(record.len(), 1);
    assert_eq!(record.get(0), Some("a"));
}

#[test]
fn text_record_truncate_to_zero_clears_all_bytes() {
    let mut record = TextRecord::new();
    record.push_field("hello");
    record.truncate(0);
    assert_eq!(record.len(), 0);
    assert_eq!(record.as_slice(), "");
}

#[test]
fn text_record_truncate_does_nothing_when_new_len_exceeds_current() {
    let mut record = TextRecord::new();
    record.push_field("a");
    record.set_location(4..6, 2);
    record.truncate(5);
    assert_eq!(record.len(), 1);
    assert_eq!(record.byte_range(), 4..6);
    assert_eq!(record.index(), 2);
}

#[test]
fn text_record_clear_removes_all_fields_and_resets_metadata() {
    let mut record = TextRecord::new();
    record.push_field("a");
    record.push_field("b");
    record.set_location(0..5, 3);
    record.clear();
    assert!(record.is_empty());
    assert_eq!(record.byte_range(), 0..0);
    assert_eq!(record.index(), 0);
}

#[test]
fn text_record_capacity_accessors_and_shrink() {
    let mut record = TextRecord::with_capacity(4, 32);
    assert!(record.byte_capacity() >= 32);
    assert!(record.field_capacity() >= 4);
    record.push_field("hello");
    record.shrink_to_fit();
    assert!(record.byte_capacity() >= 5);
}

#[test]
fn text_record_index_operator_borrows_field_by_position() {
    let mut record = TextRecord::new();
    record.push_field("first");
    record.push_field("second");
    assert_eq!(&record[0], "first");
    assert_eq!(&record[1], "second");
}

#[test]
#[should_panic(expected = "field index out of bounds: the len is 2 but the index is 5")]
fn text_record_index_panic_names_the_index_and_field_count() {
    let mut record = TextRecord::new();
    record.push_field("first");
    record.push_field("second");
    let _ = &record[5];
}

#[test]
fn text_record_from_vec_string_creates_record_with_all_fields() {
    let fields = vec!["alpha".to_owned(), "beta".to_owned()];
    let record = TextRecord::from(fields);
    assert_eq!(record.len(), 2);
    assert_eq!(record.get(0), Some("alpha"));
    assert_eq!(record.get(1), Some("beta"));
}

#[test]
fn text_record_extend_appends_multiple_fields() {
    let mut record = TextRecord::new();
    record.push_field("start");
    record.extend(["second", "third"]);
    assert_eq!(record.len(), 3);
    assert_eq!(record.get(2), Some("third"));
}

#[test]
fn text_record_into_vec_string_collects_owned_fields() {
    let mut record = TextRecord::new();
    record.push_field("one");
    record.push_field("two");
    let v: Vec<String> = Vec::from(record);
    assert_eq!(v, ["one", "two"]);
}

#[test]
fn text_record_try_from_byte_record_ref_succeeds_for_valid_utf8() {
    let mut br = ByteRecord::new();
    br.push_field(b"hello");
    let tr = TextRecord::try_from(&br).expect("valid UTF-8");
    assert_eq!(tr.get(0), Some("hello"));
}

#[test]
fn text_record_try_from_byte_record_ref_rejects_invalid_utf8() {
    let mut br = ByteRecord::new();
    br.push_field(b"\xff");
    TextRecord::try_from(&br).expect_err("TryFrom<&ByteRecord> must fail for invalid UTF-8");
}

#[test]
fn text_record_try_from_owned_byte_record_rejects_invalid_utf8() {
    let mut br = ByteRecord::new();
    br.push_field(b"\xff\xfe");
    TextRecord::try_from(br).expect_err("invalid UTF-8 must fail");
}

#[test]
fn text_record_try_from_parsed_record_rejects_invalid_utf8() -> Result<(), Box<dyn StdError>> {
    let input = b"\xff,ok\n";
    let mut parser = unheaded(input);
    let mut line = parser.next_line()?.expect("line present");
    let record = line.record()?;
    TextRecord::try_from(&record).expect_err("field with invalid UTF-8");
    Ok(())
}

// ══════════════════════════════════════════════════════════════════════════════
// ByteRecord
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn byte_record_push_null_carries_no_bytes_and_preserves_field_count() {
    let mut record = ByteRecord::new();
    record.push_field("a");
    record.push_null();
    record.push_field("");
    record.push_null();

    assert_eq!(record.len(), 4);
    assert_eq!(record.is_null(0), Some(false));
    assert_eq!(record.is_null(1), Some(true));
    assert_eq!(record.is_null(2), Some(false));
    assert_eq!(record.is_null(3), Some(true));
    assert_eq!(record.is_null(4), None);

    // NULL fields yield empty bytes, same as a present-empty field, so
    // field counts and iteration widths are unaffected by NULL.
    assert_eq!(record.get(1), Some(b"".as_slice()));
    assert_eq!(record.get(3), Some(b"".as_slice()));
    assert_eq!(
        record.iter().collect::<Vec<_>>(),
        [b"a".as_slice(), b"".as_slice(), b"".as_slice(), b"".as_slice(),]
    );
}

#[test]
fn byte_record_set_null_clears_bytes_and_flags_the_field() {
    let mut record = ByteRecord::new();
    record.push_field("alpha");
    record.push_field("beta");
    record.push_field("gamma");

    assert!(record.set_null(1));
    assert_eq!(record.is_null(1), Some(true));
    assert_eq!(record.get(1), Some(b"".as_slice()));
    // Neighboring fields are untouched.
    assert_eq!(record.get(0), Some(b"alpha".as_slice()));
    assert_eq!(record.get(2), Some(b"gamma".as_slice()));
    assert_eq!(record.len(), 3);

    // Setting content on a NULL field clears the NULL flag again.
    record.set_field(1, "new");
    assert_eq!(record.is_null(1), Some(false));
    assert_eq!(record.get(1), Some(b"new".as_slice()));

    assert!(!record.set_null(99));
}

// P5 added an equal-length short circuit to `set_field` that copies in place
// rather than splicing and rewriting every later endpoint. It must still clear
// the NULL flag, leave every neighbor's boundary where it was, and behave the
// same for the zero-length case a NULL field presents.
#[test]
fn byte_record_set_field_equal_length_preserves_every_other_boundary() {
    let mut record = ByteRecord::new();
    record.push_field("alpha");
    record.push_field("beta");
    record.push_field("gamma");
    record.push_null();
    record.push_field("delta");

    assert!(record.set_field(1, "BETA"));
    assert_eq!(record.get(1), Some(b"BETA".as_slice()));
    assert_eq!(record.is_null(1), Some(false));
    assert_eq!(record.get(0), Some(b"alpha".as_slice()));
    assert_eq!(record.get(2), Some(b"gamma".as_slice()));
    assert_eq!(record.get(3), Some(b"".as_slice()));
    assert_eq!(record.is_null(3), Some(true));
    assert_eq!(record.get(4), Some(b"delta".as_slice()));
    assert_eq!(record.len(), 5);

    // A NULL field holds no bytes, so an empty replacement is the equal-length
    // case and must still clear the flag.
    assert!(record.set_field(3, ""));
    assert_eq!(record.is_null(3), Some(false));
    assert_eq!(record.get(3), Some(b"".as_slice()));
    assert_eq!(record.get(4), Some(b"delta".as_slice()));

    // And the last field, where there is no later endpoint at all.
    assert!(record.set_field(4, "DELTA"));
    assert_eq!(record.get(4), Some(b"DELTA".as_slice()));
    assert_eq!(record.len(), 5);
}

#[test]
fn byte_record_parse_and_get_str_treat_null_as_none() {
    let mut record = ByteRecord::new();
    record.push_field("42");
    record.push_null();
    record.push_field("");

    assert_eq!(record.parse::<u32>(0).expect("valid numeric field"), Some(42));
    assert_eq!(record.get_str(0).expect("valid UTF-8 field"), Some("42"));

    assert_eq!(record.parse::<u32>(1).expect("NULL field"), None);
    assert_eq!(record.get_str(1).expect("NULL field"), None);

    record.parse::<u32>(2).expect_err("empty numeric field should fail");
    assert_eq!(record.get_str(2).expect("valid UTF-8 field"), Some(""));

    assert_eq!(record.parse::<u32>(3).expect("absent field"), None);
    assert_eq!(record.get_str(3).expect("absent field"), None);
}

#[test]
fn byte_record_parse_from_str_matches_parse_for_valid_fields() {
    let mut record = ByteRecord::new();
    record.push_field("42");
    record.push_null();

    assert_eq!(record.parse::<u32>(0).expect("valid digits"), Some(42));
    assert_eq!(record.parse_from_str::<u32>(0).expect("valid digits"), Some(42));

    // NULL short-circuits identically on both paths.
    assert_eq!(record.parse::<u32>(1).expect("NULL field"), None);
    assert_eq!(record.parse_from_str::<u32>(1).expect("NULL field"), None);

    // Absent indices stay `Ok(None)` on both paths.
    assert_eq!(record.parse::<u32>(2).expect("absent field"), None);
    assert_eq!(record.parse_from_str::<u32>(2).expect("absent field"), None);
}

#[test]
fn byte_record_clone_from_copies_fields_in_place() {
    let mut src = ByteRecord::new();
    src.push_field(b"hello");
    src.push_field(b"world");
    src.set_location(0..10, 2);
    let mut dst = ByteRecord::new();
    dst.clone_from(&src);
    assert_eq!(dst.get(0), Some(b"hello".as_slice()));
    assert_eq!(dst.get(1), Some(b"world".as_slice()));
    assert_eq!(dst.byte_range(), 0..10);
    assert_eq!(dst.index(), 2);
}

#[test]
fn byte_record_is_empty_true_for_new_record() {
    let record = ByteRecord::new();
    assert!(record.is_empty());
    let mut nonempty = ByteRecord::new();
    nonempty.push_field(b"x");
    assert!(!nonempty.is_empty());
}

#[test]
fn byte_record_field_capacity_reflects_reserved_fields() {
    let record = ByteRecord::with_capacity(8, 64);
    assert!(record.field_capacity() >= 8);
}

#[test]
fn byte_record_range_returns_byte_offsets_of_fields() {
    let mut record = ByteRecord::new();
    record.push_field(b"abc");
    record.push_field(b"de");
    assert_eq!(record.range(0), Some(0..3));
    assert_eq!(record.range(1), Some(3..5));
    assert_eq!(record.range(99), None);
}

#[test]
fn byte_record_get_str_returns_error_for_invalid_utf8() {
    let mut record = ByteRecord::new();
    record.push_field(b"\xff");
    let err = record.get_str(0).expect_err("not valid UTF-8");
    assert!(matches!(err.kind(), ErrorKind::InvalidUtf8(_)));
}

#[test]
fn byte_record_parse_from_str_returns_none_for_null_field() -> Result<(), Box<dyn StdError>> {
    let mut record = ByteRecord::new();
    record.push_null();
    let result = record.parse_from_str::<u32>(0)?;
    assert_eq!(result, None);
    Ok(())
}

#[test]
fn byte_record_parse_from_str_returns_none_for_absent_field() -> Result<(), Box<dyn StdError>> {
    let record = ByteRecord::new();
    let result = record.parse_from_str::<u32>(0)?;
    assert_eq!(result, None);
    Ok(())
}

#[test]
fn byte_record_parse_from_str_returns_error_for_invalid_utf8() {
    let mut record = ByteRecord::new();
    record.push_field(b"\xff");
    let err = record.parse_from_str::<u32>(0).expect_err("invalid UTF-8");
    assert!(matches!(err.kind(), ErrorKind::InvalidUtf8(_)));
}

#[test]
fn byte_record_parse_from_str_returns_error_for_invalid_value() {
    let mut record = ByteRecord::new();
    record.push_field(b"not_a_number");
    record.parse_from_str::<u32>(0).expect_err("not a valid u32");
}

#[test]
fn byte_record_to_text_record_converts_valid_utf8() {
    let mut record = ByteRecord::new();
    record.push_field(b"hello");
    let tr = TextRecord::try_from(&record).expect("valid UTF-8");
    assert_eq!(tr.get(0), Some("hello"));
}

#[test]
fn byte_record_truncate_to_zero_removes_all_fields() {
    let mut record = ByteRecord::new();
    record.push_field(b"a");
    record.push_field(b"b");
    record.truncate(0);
    assert_eq!(record.len(), 0);
    assert_eq!(record.bytes_len(), 0);
}

#[test]
fn byte_record_truncate_to_mid_removes_trailing_fields() {
    let mut record = ByteRecord::new();
    record.push_field(b"a");
    record.push_field(b"b");
    record.push_field(b"c");
    record.truncate(1);
    assert_eq!(record.len(), 1);
    assert_eq!(record.get(0), Some(b"a".as_slice()));
}

#[test]
fn byte_record_truncate_does_nothing_when_new_len_exceeds_current() {
    let mut record = ByteRecord::new();
    record.push_field(b"x");
    record.truncate(5);
    assert_eq!(record.len(), 1);
}

#[test]
fn byte_record_index_operator_borrows_field_by_position() {
    let mut record = ByteRecord::new();
    record.push_field(b"first");
    record.push_field(b"second");
    assert_eq!(&record[0], b"first");
}

#[test]
fn byte_record_index_second_field_uses_previous_end() {
    let mut record = ByteRecord::new();
    record.push_field(b"first");
    record.push_field(b"second");
    assert_eq!(&record[1], b"second");
}

#[test]
#[should_panic(expected = "field index out of bounds: the len is 2 but the index is 2")]
fn byte_record_index_panic_names_the_index_and_field_count() {
    let mut record = ByteRecord::new();
    record.push_field(b"first");
    record.push_field(b"second");
    let _ = &record[2];
}

#[test]
fn byte_record_into_vec_vec_u8_collects_fields() {
    let mut record = ByteRecord::new();
    record.push_field(b"one");
    record.push_field(b"two");
    let v: Vec<Vec<u8>> = Vec::from(record);
    assert_eq!(v, [b"one".to_vec(), b"two".to_vec()]);
}

#[test]
fn byte_record_from_iterator_collects_all_fields() {
    let record: ByteRecord = [b"a".as_slice(), b"b"].into_iter().collect();
    assert_eq!(record.len(), 2);
    assert_eq!(record.get(1), Some(b"b".as_slice()));
}

#[test]
fn byte_record_extend_appends_fields() {
    let mut record = ByteRecord::new();
    record.push_field(b"start");
    record.extend([b"second".as_slice(), b"third"]);
    assert_eq!(record.len(), 3);
}

// ══════════════════════════════════════════════════════════════════════════════
// Record::parse_from_str
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn record_parse_from_str_returns_none_for_null_field() -> Result<(), Box<dyn StdError>> {
    // An empty unquoted field is NULL in PostgresCsv mode.
    let input = b",notempty\n";
    let opts = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(input, FormatOptions::POSTGRES_COPY_CSV, opts)?;
    let mut line = parser.next_line()?.expect("line present");
    let record = line.record()?;
    assert_eq!(record.is_null(0), Some(true));
    let result = record.parse_from_str::<u32>(0)?;
    assert_eq!(result, None);
    Ok(())
}

#[test]
fn record_parse_from_str_returns_none_for_absent_field() -> Result<(), Box<dyn StdError>> {
    let input = b"one\n";
    let mut parser = unheaded(input);
    let mut line = parser.next_line()?.expect("line present");
    let record = line.record()?;
    let result = record.parse_from_str::<u32>(99)?;
    assert_eq!(result, None);
    Ok(())
}

#[test]
fn record_parse_from_str_returns_error_for_unparseable_field() -> Result<(), Box<dyn StdError>> {
    let input = b"not_a_number\n";
    let mut parser = unheaded(input);
    let mut line = parser.next_line()?.expect("line present");
    let record = line.record()?;
    record.parse_from_str::<u32>(0).expect_err("not a number");
    Ok(())
}

// ══════════════════════════════════════════════════════════════════════════════
// Record — borrowed view
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn record_clone_reads_the_same_fields_alongside_the_original() -> Result<(), Box<dyn StdError>> {
    let input = b"alpha,,gamma\n";
    let opts = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(input, FormatOptions::POSTGRES_COPY_CSV, opts)?;
    let mut line = parser.next_line()?.expect("line present");
    let record = line.record()?;

    let copy = record.clone();

    // Both views stay usable, so the clone borrows the parser rather than
    // taking the original's place.
    assert_eq!(copy.len(), record.len());
    assert_eq!(copy.index(), record.index());
    assert_eq!(copy.byte_range(), record.byte_range());
    for field in 0..record.len() {
        assert_eq!(copy.get(field), record.get(field));
        assert_eq!(copy.is_null(field), record.is_null(field));
    }
    assert_eq!(copy.get(0), Some(&b"alpha"[..]));
    assert_eq!(copy.is_null(1), Some(true));
    Ok(())
}

// ══════════════════════════════════════════════════════════════════════════════
// config
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn whitespace_default_equals_none() {
    assert_eq!(Whitespace::default(), Whitespace::NONE);
}

#[test]
fn slice_parser_rejects_zero_buffer_capacity() {
    let opts = ParseOptions::new().buffer_capacity(0);
    SliceReader::with_options(b"".as_slice(), FormatOptions::CSV, opts).expect_err("zero buffer capacity must be rejected");
}

#[test]
fn slice_parser_rejects_delimiter_equal_to_quote_byte() {
    let format = FormatOptions::CSV.delimiter(b'"');
    SliceReader::with_options(b"".as_slice(), format, ParseOptions::new()).expect_err("delimiter == quote must be rejected");
}

// ══════════════════════════════════════════════════════════════════════════════
// field_ends — whitespace trimming during parsing
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn trim_unquoted_only_keeps_quoted_whitespace() -> Result<(), Box<dyn StdError>> {
    // Whitespace::exempts_quoted() == true triggers the per-field trim path in
    // the engine rather than the fast bulk-trim path.
    let format = FormatOptions::CSV.trim(Whitespace::FIELDS.unquoted_only());
    let opts = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(b" a ,\"  b  \"\n", format, opts)?;
    let mut line = parser.next_line()?.expect("line");
    let record = line.record()?;
    assert_eq!(record.get_str(0)?, Some("a"));
    // unquoted_only(): quoted field keeps its whitespace
    assert_eq!(record.get_str(1)?, Some("  b  "));
    Ok(())
}

#[test]
fn trim_fields_trims_unquoted_whitespace() -> Result<(), Box<dyn StdError>> {
    // Whitespace::applies_to_scope() is used by the bulk-trim path when
    // exempts_quoted() is false.
    let format = FormatOptions::CSV.trim(Whitespace::FIELDS);
    let opts = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(b" a , b \n", format, opts)?;
    let mut line = parser.next_line()?.expect("line");
    let record = line.record()?;
    assert_eq!(record.get_str(0)?, Some("a"));
    assert_eq!(record.get_str(1)?, Some("b"));
    Ok(())
}

#[test]
fn trim_fields_owned_record_triggers_applies_to_scope() -> Result<(), Box<dyn StdError>> {
    // `applies_to_scope` is called on the owned-record code path (read_byte_record_into).
    let format = FormatOptions::CSV.trim(Whitespace::FIELDS);
    let opts = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(b" a , b \n", format, opts)?;
    let mut line = parser.next_line()?.expect("line");
    let mut record = ByteRecord::new();
    line.read_byte_record_into(&mut record)?;
    assert_eq!(record.get(0), Some(b"a".as_slice()));
    assert_eq!(record.get(1), Some(b"b".as_slice()));
    Ok(())
}

#[test]
fn trim_unquoted_only_owned_triggers_exempts_quoted() -> Result<(), Box<dyn StdError>> {
    // `exempts_quoted` is checked inside `needs_general_parsing` which decides
    // the engine path when the parser initializes. This variant exercises the
    // owned path (read_byte_record_into) so the engine is actually instantiated.
    let format = FormatOptions::CSV.trim(Whitespace::FIELDS.unquoted_only());
    let opts = ParseOptions::new().headers(Headers::None);
    let mut parser = SliceReader::with_options(b" a ,\"  b  \"\n", format, opts)?;
    let mut line = parser.next_line()?.expect("line");
    let mut record = ByteRecord::new();
    line.read_byte_record_into(&mut record)?;
    assert_eq!(record.get(0), Some(b"a".as_slice()));
    assert_eq!(record.get(1), Some(b"  b  ".as_slice()));
    Ok(())
}

// ══════════════════════════════════════════════════════════════════════════════
// convert — from_bytes_via_str via char and network-address types
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn char_from_bytes_parses_single_character() {
    assert_eq!(char::from_bytes(b"A"), Ok('A'));
    assert_eq!(char::from_bytes(b"\xc3\xa9"), Ok('\u{e9}'));
}

#[test]
fn char_from_bytes_rejects_multiple_characters() {
    char::from_bytes(b"ab").expect_err("two characters is not one char");
}

#[test]
fn char_from_bytes_rejects_invalid_utf8() {
    // Covers the Err branch of as_utf8(bytes)? inside from_bytes_via_str.
    char::from_bytes(b"\xff").expect_err("invalid UTF-8 sequence");
}

#[test]
fn ipv4addr_from_bytes_parses_dotted_quad() {
    assert_eq!(Ipv4Addr::from_bytes(b"127.0.0.1"), Ok(Ipv4Addr::LOCALHOST));
}

#[test]
fn ipaddr_from_bytes_parses_ipv4_address() {
    let expected: IpAddr = "10.0.0.1".parse().expect("valid");
    assert_eq!(IpAddr::from_bytes(b"10.0.0.1"), Ok(expected));
}

fn kind<T: FromBytes<Err = ErrorKind> + core::fmt::Debug>(bytes: &[u8]) -> ErrorKind {
    T::from_bytes(bytes).expect_err("conversion should fail")
}

#[test]
fn unsigned_integers_round_trip_without_utf8_validation() {
    assert_eq!(u8::from_bytes(b"255"), Ok(255));
    assert_eq!(u16::from_bytes(b"65535"), Ok(65535));
    assert_eq!(u32::from_bytes(b"650706"), Ok(650_706));
    assert_eq!(u64::from_bytes(b"+7"), Ok(7));
    assert_eq!(u128::from_bytes(b"0"), Ok(0));
    assert_eq!(usize::from_bytes(b"12"), Ok(12));
}

#[test]
fn signed_integers_accept_both_signs() {
    assert_eq!(i8::from_bytes(b"-128"), Ok(-128));
    assert_eq!(i16::from_bytes(b"+32767"), Ok(32767));
    assert_eq!(i32::from_bytes(b"-1"), Ok(-1));
    assert_eq!(i64::from_bytes(b"9223372036854775807"), Ok(i64::MAX));
    assert_eq!(i128::from_bytes(b"-5"), Ok(-5));
    assert_eq!(isize::from_bytes(b"3"), Ok(3));
}

#[test]
fn integer_failures_report_a_precise_kind() {
    assert_eq!(kind::<u32>(b""), ErrorKind::EmptyField);
    assert_eq!(kind::<u32>(b"12a"), ErrorKind::InvalidDigit);
    assert_eq!(kind::<u32>(b"-1"), ErrorKind::InvalidDigit);
    assert_eq!(kind::<u8>(b"256"), ErrorKind::OutOfRange);
    assert_eq!(kind::<i8>(b"-129"), ErrorKind::OutOfRange);
}

#[test]
fn every_integer_type_rejects_invalid_short_digits_without_utf8_validation() {
    fn check<T: FromBytes<Err = ErrorKind> + Debug>() {
        for bytes in [b"x1".as_slice(), b"1x", b"\xff1", b"1\xff", b"+1x"] {
            assert_eq!(kind::<T>(bytes), ErrorKind::InvalidDigit, "{bytes:?}");
        }
    }
    check::<u8>();
    check::<u16>();
    check::<u32>();
    check::<u64>();
    check::<u128>();
    check::<usize>();
    check::<i8>();
    check::<i16>();
    check::<i32>();
    check::<i64>();
    check::<i128>();
    check::<isize>();
}

#[test]
fn lone_signs_are_invalid_digits_for_every_integer_type() {
    fn check<T: FromBytes<Err = ErrorKind> + Debug>() {
        assert_eq!(kind::<T>(b""), ErrorKind::EmptyField);
        assert_eq!(kind::<T>(b"+"), ErrorKind::InvalidDigit);
        assert_eq!(kind::<T>(b"-"), ErrorKind::InvalidDigit);
    }
    check::<u8>();
    check::<u16>();
    check::<u32>();
    check::<u64>();
    check::<u128>();
    check::<usize>();
    check::<i8>();
    check::<i16>();
    check::<i32>();
    check::<i64>();
    check::<i128>();
    check::<isize>();
}

#[test]
fn booleans_accept_numeric_and_textual_forms() {
    assert_eq!(bool::from_bytes(b"true"), Ok(true));
    assert_eq!(bool::from_bytes(b"1"), Ok(true));
    assert_eq!(bool::from_bytes(b"false"), Ok(false));
    assert_eq!(bool::from_bytes(b"0"), Ok(false));
    assert_eq!(kind::<bool>(b"TRUE"), ErrorKind::InvalidValue);
}

#[test]
fn floats_and_addresses_parse_scalar_values() {
    assert_eq!(f32::from_bytes(b"1.5"), Ok(1.5));
    assert_eq!(f64::from_bytes(b"-2.25"), Ok(-2.25));
    assert_eq!(char::from_bytes("é".as_bytes()), Ok('é'));
    assert_eq!(Ipv4Addr::from_bytes(b"127.0.0.1"), Ok(Ipv4Addr::LOCALHOST));
    assert_eq!(kind::<f64>(b"not a float"), ErrorKind::InvalidValue);
}

#[test]
fn float_rounding_and_signed_zero_agree_at_fast_path_exponent_boundaries() {
    for significand in [
        "0",
        "-0",
        "+0.0",
        "1.23456789012345",
        "-9.87654321098765",
        "9007199254740991",
        "16777215",
        "0.000000123456789",
    ] {
        for exponent in [
            -325, -324, -309, -308, -100, -23, -22, -11, -10, -1, 0, 1, 10, 11, 22, 23, 38, 39, 100, 308, 309,
        ] {
            for marker in ['e', 'E'] {
                let input = format!("{significand}{marker}{exponent:+}");
                let expected64: f64 = input.parse().expect("valid decimal");
                let expected32: f32 = input.parse().expect("valid decimal");
                assert_eq!(
                    f64::from_bytes(input.as_bytes()).expect("valid f64").to_bits(),
                    expected64.to_bits(),
                    "{input}",
                );
                assert_eq!(
                    f32::from_bytes(input.as_bytes()).expect("valid f32").to_bits(),
                    expected32.to_bits(),
                    "{input}",
                );
            }
        }
    }
}

#[test]
fn malformed_float_exponents_and_fractions_return_errors_without_panicking() {
    for input in [
        b".".as_slice(),
        b"+.",
        b"-.",
        b".e1",
        b"1e-",
        b"1.e+",
        b"1e-2x",
        b"1.2.3",
        b"1e++3",
        b"\xff",
        b"12345678901234567890123456789012345x",
    ] {
        assert_eq!(f32::from_bytes(input), Err(ErrorKind::InvalidValue), "{input:?}");
        assert_eq!(f64::from_bytes(input), Err(ErrorKind::InvalidValue), "{input:?}");
    }
}

#[test]
fn missing_borrowed_text_reports_the_requested_field_without_panicking() {
    let error = <&str as DecodeField<'_>>::decode_field(None, 7, "customer").expect_err("missing text");
    assert_eq!(error.kind(), ErrorKind::EmptyField);
    assert_eq!(error.location().field, 7);
    assert_eq!(error.field_name(), Some("customer"));
}

#[cfg(feature = "compact_str")]
#[test]
fn compact_text_decode_errors_preserve_the_target_and_field_identity() {
    use compact_str::CompactString;

    let mut target = CompactString::from("retained");
    for input in [None, Some(b"\xff".as_slice())] {
        let error = target
            .decode_field_into(input, 9, "compact")
            .expect_err("missing or invalid compact text");
        assert_eq!(error.location().field, 9);
        assert_eq!(error.field_name(), Some("compact"));
        assert_eq!(target, "retained");
    }
    let error = <CompactString as DecodeField<'_>>::decode_field(None, 4, "name").expect_err("missing compact text");
    assert_eq!(error.kind(), ErrorKind::EmptyField);
    assert_eq!(error.location().field, 4);
    assert_eq!(error.field_name(), Some("name"));
}

#[test]
fn combining_recovery_switches_enables_only_the_requested_relaxations() {
    use coseva::config::{Recovery, Syntax};

    for assigned in [false, true] {
        let recovery = if assigned {
            let mut recovery = Recovery::QUOTING;
            recovery |= Recovery::UNQUOTED_QUOTES;
            recovery
        } else {
            Recovery::QUOTING | Recovery::UNQUOTED_QUOTES
        };
        let format = FormatOptions::CSV.syntax(Syntax::Compatible(recovery));
        let input = b"\"a,b\",c\"d\n";
        let mut reader =
            SliceReader::with_options(input, format, ParseOptions::new().headers(Headers::None)).expect("valid recovery policy");
        let mut line = reader.next_line().expect("read").expect("record");
        let record = line.record().expect("both selected relaxations apply");
        assert_eq!(record.iter().collect::<Vec<_>>(), [b"a,b", b"c\"d"]);
        let mut reader =
            SliceReader::with_options(b"\"a\" x,b\n", format, ParseOptions::new().headers(Headers::None)).expect("valid recovery policy");
        let error = reader
            .next_line()
            .expect("position")
            .expect("record")
            .record()
            .expect_err("trailing whitespace recovery was not selected");
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b' '));
    }
}

/// Floats bypass `FromStr` entirely, so every accepted form, every
/// rejected form, and the exact rounding must still agree with it.
#[test]
fn floats_agree_with_from_str_on_every_form() {
    const CASES: &[&str] = &[
        "1.5",
        "-2.25",
        "0",
        "-0",
        "+5",
        ".5",
        "+.5",
        "-.5",
        "5.",
        "000000001.5",
        "1e10",
        "1E10",
        "1e-10",
        "3.141592653589793",
        "2.2250738585072011e-308",
        "4.9406564584124654e-324",
        "1.7976931348623157e308",
        "1.7976931348623157e309",
        "1.5e400",
        "-1.5e400",
        "1e-400",
        "1e1000000000000",
        "inf",
        "-inf",
        "+inf",
        "INF",
        "infinity",
        "Infinity",
        "nan",
        "NaN",
        "",
        " 1.5",
        "1.5 ",
        "1_000",
        "1,5",
        "1.5f",
        "0x1p3",
        "1e",
        "1e+",
        "--1",
        "not a float",
    ];

    /// Agreement means the same value bit-for-bit, or the same rejection.
    macro_rules! agrees {
        ($ty:ty, $case:expr, $bytes:expr) => {{
            let agrees = match (<$ty>::from_bytes($bytes), $case.parse::<$ty>()) {
                (Ok(ours), Ok(theirs)) => ours.to_bits() == theirs.to_bits() || (ours.is_nan() && theirs.is_nan()),
                (Err(_), Err(_)) => true,
                _ => false,
            };
            assert!(agrees, concat!(stringify!($ty), " {:?} disagrees with FromStr"), $case);
        }};
    }

    for case in CASES {
        let bytes = case.as_bytes();
        agrees!(f64, case, bytes);
        agrees!(f32, case, bytes);
    }
}

/// An empty field is reported as empty rather than as a bad value.
#[test]
fn empty_float_input_reports_an_empty_kind() {
    assert_eq!(kind::<f64>(b""), ErrorKind::EmptyField);
    assert_eq!(kind::<f32>(b""), ErrorKind::EmptyField);
}

#[test]
fn strings_require_utf8_but_byte_vectors_do_not() {
    assert_eq!(String::from_bytes(b"Boston"), Ok(String::from("Boston")));
    assert!(matches!(kind::<String>(&[0xFF]), ErrorKind::InvalidUtf8(_)));
    assert_eq!(Vec::<u8>::from_bytes(&[0xFF]), Ok(Vec::from([0xFF])));
}

/// Integer parsing agrees with the standard library either side of the digit
/// count below which overflow is impossible.
///
/// The parser skips its range checks for short inputs, so the boundary between
/// that path and the checked one is exercised from both sides for every width,
/// including leading zeros and signs that lengthen the input without changing
/// the value.
#[test]
fn integers_match_the_standard_library_across_the_unchecked_digit_boundary() {
    macro_rules! check {
        ($ty:ty, $( $text:expr ),* $(,)?) => {{
            for text in [$( $text ),*] {
                let ours = <$ty>::from_bytes(text.as_bytes());
                let theirs = text.parse::<$ty>();
                match (ours, theirs) {
                    (Ok(ours), Ok(theirs)) => assert_eq!(
                        ours, theirs,
                        "{} disagreed on {text:?}", stringify!($ty)
                    ),
                    (Err(_), Err(_)) => {}
                    (ours, theirs) => panic!(
                        "{} disagreed on {text:?}: {ours:?} vs {theirs:?}",
                        stringify!($ty)
                    ),
                }
            }
        }};
    }

    check!(u8, "0", "9", "99", "100", "255", "256", "0255", "00255", "999");
    check!(i8, "0", "99", "100", "127", "128", "-99", "-100", "-128", "-129");
    check!(u16, "9999", "10000", "65535", "65536", "099999");
    check!(i16, "9999", "32767", "32768", "-32768", "-32769");
    check!(u32, "999999999", "1000000000", "4294967295", "4294967296", "0004294967295",);
    check!(i32, "999999999", "2147483647", "2147483648", "-2147483648", "-2147483649");
    check!(
        u64,
        "9999999999999999999",
        "10000000000000000000",
        "18446744073709551615",
        "18446744073709551616",
    );
    check!(
        i64,
        "999999999999999999",
        "-999999999999999999",
        "-123456789",
        "9223372036854775807",
        "9223372036854775808",
        "-9223372036854775808",
        "-9223372036854775809",
    );
    check!(
        u128,
        "340282366920938463463374607431768211455",
        "340282366920938463463374607431768211456",
    );
    check!(
        i128,
        "123456789",
        "-123456789",
        "170141183460469231731687303715884105727",
        "170141183460469231731687303715884105728",
        "-170141183460469231731687303715884105728",
    );

    // Every value a byte can hold, over the whole boundary neighborhood.
    for value in 0..=u8::MAX {
        assert_eq!(u8::from_bytes(value.to_string().as_bytes()), Ok(value));
    }
    for value in i8::MIN..=i8::MAX {
        assert_eq!(i8::from_bytes(value.to_string().as_bytes()), Ok(value));
    }

    // A non-digit past the boundary is still reported as such, not as a range
    // failure, on both paths.
    assert_eq!(kind::<u32>(b"12x"), ErrorKind::InvalidDigit);
    assert_eq!(kind::<u32>(b"1234567890x"), ErrorKind::InvalidDigit);
    assert_eq!(kind::<u32>(b"4294967296"), ErrorKind::OutOfRange);
}

/// Valid multi-byte UTF-8 survives the ASCII screen that fronts validation.
///
/// The screen only settles all-ASCII input, so these exercise the fallback and
/// pin that it neither rejects well-formed text nor accepts malformed text.
#[test]
fn non_ascii_fields_decode_through_the_validation_fallback() {
    for text in ["café", "naïve café", "日本語", "🎉", "aaaaaaaé", "aaaaaaaaaaaaaaaé"] {
        assert_eq!(String::from_bytes(text.as_bytes()), Ok(String::from(text)));
    }

    // Truncated and over-long sequences, including one placed past the first
    // word so a word-at-a-time screen cannot mask it.
    for bad in [
        [0xC3].as_slice(),
        &[0xE6, 0x97],
        &[0xF0, 0x9F, 0x8E],
        &[0x80],
        &[0xC0, 0xAF],
        &[b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', 0xFF],
        &[
            b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', b'a', 0xC3,
        ],
    ] {
        assert!(
            matches!(kind::<String>(bad), ErrorKind::InvalidUtf8(_)),
            "expected invalid UTF-8 for {bad:?}"
        );
    }
}

#[test]
fn optional_values_treat_empty_input_as_absent() {
    assert_eq!(Option::<u32>::from_bytes(b""), Ok(None));
    assert_eq!(Option::<u32>::from_bytes(b"7"), Ok(Some(7)));
    assert_eq!(kind::<Option<u32>>(b"x"), ErrorKind::InvalidDigit);
}

// ══════════════════════════════════════════════════════════════════════════════
// conversion — CollectVisitor, DecodeField, EncodeField, CsvDecode defaults
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn collect_visitor_is_empty_reflects_accumulated_field_count() {
    let mut visitor = CollectVisitor::new();
    assert!(visitor.is_empty());
    visitor.visit_field(0, "f", b"x").expect("visit_field succeeds");
    assert!(!visitor.is_empty());
}

/// A hand-written [`CsvDecode`] that does not override `csv_decode_into`,
/// exercising the default implementation.
struct ManualRow {
    value: u32,
}

impl<'record> CsvDecode<'record> for ManualRow {
    fn csv_decode<R>(record: &R) -> Result<Self, Error>
    where
        R: DecodeRecord<'record> + ?Sized,
    {
        Ok(Self {
            value: <u32 as DecodeField<'record>>::decode_field(record.get_field(0), 0, "value")?,
        })
    }

    fn field_names() -> &'static [&'static str] {
        &["value"]
    }
}

#[test]
fn records_decode_natively_without_an_adapter() -> Result<(), Box<dyn StdError>> {
    let owned = ByteRecord::from_iter(["77", "ignored"]);
    assert_eq!(owned.decode::<ManualRow>()?.value, 77);

    let mut parser = unheaded(b"41,x\nnope\n");
    let mut line = parser.next_line()?.expect("first line");
    assert_eq!(line.record()?.decode::<ManualRow>()?.value, 41);
    let mut line = parser.next_line()?.expect("second line");
    let error = line.record()?.decode::<ManualRow>().map(|row| row.value).expect_err("not a number");
    assert_eq!(error.kind(), ErrorKind::InvalidDigit);
    assert_eq!(error.field_name(), Some("value"));
    Ok(())
}

#[test]
fn csv_decode_into_default_delegates_to_csv_decode() {
    let mut record = ByteRecord::new();
    record.push_field(b"77");
    let record_ref = ByteRecordRef::new(&record);
    let mut row = ManualRow { value: 0 };
    row.csv_decode_into(&record_ref).expect("decode succeeds");
    assert_eq!(row.value, 77);
}

#[test]
fn csv_decode_into_default_error_path_propagates() {
    let mut record = ByteRecord::new();
    record.push_field(b"not_a_number");
    let record_ref = ByteRecordRef::new(&record);
    let mut row = ManualRow { value: 0 };
    row.csv_decode_into(&record_ref).expect_err("non-numeric field must fail");
}

#[test]
fn decode_field_into_default_impl_updates_value_in_place() {
    let mut val: i32 = 0;
    <i32 as DecodeField<'_>>::decode_field_into(&mut val, Some(b"42"), 0, "n").expect("decode succeeds");
    assert_eq!(val, 42);
}

#[test]
fn decode_field_into_default_error_path_propagates() {
    let mut val: i32 = 0;
    <i32 as DecodeField<'_>>::decode_field_into(&mut val, Some(b"not_a_number"), 0, "n").expect_err("invalid bytes must fail");
}

#[test]
fn decode_field_into_from_record_default_impl_reads_from_record() {
    let mut record = ByteRecord::new();
    record.push_field(b"99");
    let record_ref = ByteRecordRef::new(&record);
    let mut val: u64 = 0;
    <u64 as DecodeField<'_>>::decode_field_into_from_record(&mut val, &record_ref, 0, "n").expect("decode succeeds");
    assert_eq!(val, 99);
}

#[test]
fn decode_field_into_from_record_default_error_path_propagates() {
    let mut record = ByteRecord::new();
    record.push_field(b"not_a_number");
    let record_ref = ByteRecordRef::new(&record);
    let mut val: u64 = 0;
    <u64 as DecodeField<'_>>::decode_field_into_from_record(&mut val, &record_ref, 0, "n").expect_err("invalid bytes must fail");
}

#[test]
fn decode_field_str_ref_rejects_invalid_utf8() {
    let err = <&str as DecodeField<'_>>::decode_field(Some(b"\xff"), 0, "f").expect_err("invalid UTF-8");
    assert!(matches!(err.kind(), ErrorKind::InvalidUtf8(_)));
}

#[test]
fn decode_field_string_rejects_invalid_utf8() {
    let err = <String as DecodeField<'_>>::decode_field(Some(b"\xff"), 0, "f").expect_err("invalid UTF-8");
    assert!(matches!(err.kind(), ErrorKind::InvalidUtf8(_)));
}

#[test]
fn decode_field_string_into_rejects_invalid_utf8() {
    let mut s = String::new();
    let err = <String as DecodeField<'_>>::decode_field_into(&mut s, Some(b"\xff"), 0, "f").expect_err("invalid UTF-8");
    assert!(matches!(err.kind(), ErrorKind::InvalidUtf8(_)));
}

#[test]
fn decode_field_f32_empty_reports_empty_field_error() {
    let err = <f32 as DecodeField<'_>>::decode_field(Some(b""), 0, "f").expect_err("empty f32 field");
    assert_eq!(err.kind(), ErrorKind::EmptyField);
}

#[test]
fn decode_field_f64_empty_reports_empty_field_error() {
    let err = <f64 as DecodeField<'_>>::decode_field(Some(b""), 0, "f").expect_err("empty f64 field");
    assert_eq!(err.kind(), ErrorKind::EmptyField);
}

#[test]
fn decode_field_f32_invalid_reports_invalid_value_error() {
    let err = <f32 as DecodeField<'_>>::decode_field(Some(b"not_a_float"), 0, "f").expect_err("invalid f32 bytes");
    assert_eq!(err.kind(), ErrorKind::InvalidValue);
}

#[test]
fn decode_field_f64_invalid_reports_invalid_value_error() {
    let err = <f64 as DecodeField<'_>>::decode_field(Some(b"xyz"), 0, "f").expect_err("invalid f64 bytes");
    assert_eq!(err.kind(), ErrorKind::InvalidValue);
}

#[test]
fn option_decode_field_into_from_record_null_aware_null_field_yields_none() {
    let mut record = ByteRecord::new();
    record.push_null();
    let record_ref = ByteRecordRef::new(&record);
    let mut val: Option<i32> = Some(99);
    <Option<i32> as DecodeField<'_>>::decode_field_into_from_record(&mut val, &record_ref, 0, "n").expect("null decodes to None");
    assert_eq!(val, None);
}

#[test]
fn option_decode_field_into_from_record_null_aware_absent_field_yields_none() {
    // A null-aware record with only a push_null at index 0; index 1 is absent.
    let mut record = ByteRecord::new();
    record.push_null();
    let record_ref = ByteRecordRef::new(&record);
    let mut val: Option<i32> = Some(7);
    <Option<i32> as DecodeField<'_>>::decode_field_into_from_record(&mut val, &record_ref, 1, "n").expect("absent field decodes to None");
    assert_eq!(val, None);
}

#[test]
fn option_decode_field_into_from_record_null_aware_present_fills_none_slot() {
    // `decode_some_into` with slot=None allocates Some (covers the else branch).
    let mut record = ByteRecord::new();
    record.push_null(); // makes null_aware = true; index 0 is null
    record.push_field(b"42"); // index 1 is present
    let record_ref = ByteRecordRef::new(&record);
    let mut val: Option<i32> = None;
    <Option<i32> as DecodeField<'_>>::decode_field_into_from_record(&mut val, &record_ref, 1, "n").expect("present field decodes");
    assert_eq!(val, Some(42));
}

#[test]
fn option_decode_field_into_from_record_null_aware_present_updates_some_slot() {
    // `decode_some_into` with slot=Some reuses the inner value (covers the if-branch).
    let mut record = ByteRecord::new();
    record.push_null(); // makes null_aware = true
    record.push_field(b"77");
    let record_ref = ByteRecordRef::new(&record);
    let mut val: Option<i32> = Some(0);
    <Option<i32> as DecodeField<'_>>::decode_field_into_from_record(&mut val, &record_ref, 1, "n").expect("present field updates slot");
    assert_eq!(val, Some(77));
}

#[test]
fn decode_some_into_error_path_propagates_when_slot_is_none() {
    // decode_some_into is reached via Option::decode_field_into_from_record on a
    // null-aware record with a present but invalid field.
    let mut record = ByteRecord::new();
    record.push_null(); // sets null_aware = true; index 0 is null
    record.push_field(b"not_a_number"); // index 1 is present but invalid
    let record_ref = ByteRecordRef::new(&record);
    let mut val: Option<i32> = None;
    <Option<i32> as DecodeField<'_>>::decode_field_into_from_record(&mut val, &record_ref, 1, "n")
        .expect_err("invalid bytes propagate through decode_some_into");
}

#[test]
fn encode_field_slice_passes_bytes_to_visitor() {
    let mut visitor = CollectVisitor::new();
    <[u8] as EncodeField>::encode_to(b"hello", 0, "f", &mut visitor).expect("encodes");
    assert_eq!(visitor.fields(), &[b"hello".to_vec()]);
}

#[test]
fn encode_field_ref_slice_passes_bytes_to_visitor() {
    let mut visitor = CollectVisitor::new();
    let bytes: &[u8] = b"world";
    <&[u8] as EncodeField>::encode_to(&bytes, 0, "f", &mut visitor).expect("encodes");
    assert_eq!(visitor.fields(), &[b"world".to_vec()]);
}

#[test]
fn encode_field_str_passes_utf8_bytes_to_visitor() {
    let mut visitor = CollectVisitor::new();
    <str as EncodeField>::encode_to("hello", 0, "f", &mut visitor).expect("encodes");
    assert_eq!(visitor.fields(), &[b"hello".to_vec()]);
}

#[test]
fn encode_field_ref_str_passes_utf8_bytes_to_visitor() {
    let mut visitor = CollectVisitor::new();
    <&str as EncodeField>::encode_to(&"world", 0, "f", &mut visitor).expect("encodes");
    assert_eq!(visitor.fields(), &[b"world".to_vec()]);
}

#[test]
fn encode_field_bool_encodes_true_and_false() {
    let mut visitor = CollectVisitor::new();
    <bool as EncodeField>::encode_to(&true, 0, "f", &mut visitor).expect("true encodes");
    <bool as EncodeField>::encode_to(&false, 1, "f", &mut visitor).expect("false encodes");
    assert_eq!(visitor.fields(), &[b"true".to_vec(), b"false".to_vec()]);
}

fn null_aware_record(fields: &[Option<&str>]) -> ByteRecord {
    let mut record = ByteRecord::new();
    for field in fields {
        match field {
            Some(bytes) => record.push_field(bytes),
            None => record.push_null(),
        }
    }
    record
}

#[test]
fn decode_record_default_null_queries_are_false() {
    struct Bare;
    impl<'record> DecodeRecord<'record> for Bare {
        fn get_field(&self, _index: usize) -> Option<&'record [u8]> {
            None
        }
    }
    let bare = Bare;
    assert!(!bare.is_null_aware());
    assert!(!bare.is_field_null(0));
}

#[test]
fn byte_record_ref_delegates_null_queries() {
    let record = null_aware_record(&[Some("a"), None, Some("")]);
    let record_ref = ByteRecordRef::new(&record);
    assert!(record_ref.is_null_aware());
    assert!(!record_ref.is_field_null(0));
    assert!(record_ref.is_field_null(1));
    assert!(!record_ref.is_field_null(2));
}

#[test]
fn mapped_record_delegates_null_queries_through_mapping() {
    let record = null_aware_record(&[Some("a"), None]);
    let record_ref = ByteRecordRef::new(&record);
    // Reverse mapping: target index 0 -> source 1, target index 1 -> source 0.
    let mapped = MappedRecord::new(&record_ref, &[1, 0]);
    assert!(mapped.is_null_aware());
    assert!(mapped.is_field_null(0));
    assert!(!mapped.is_field_null(1));
}

#[test]
fn decode_field_from_record_default_forwards_to_decode_field() {
    let record = null_aware_record(&[Some("hello")]);
    let record_ref = ByteRecordRef::new(&record);
    let value = <String as DecodeField<'_>>::decode_field_from_record(&record_ref, 0, "field").expect("valid UTF-8");
    assert_eq!(value, "hello");
}

#[test]
fn option_decode_treats_empty_as_none_when_not_null_aware() {
    let mut record = ByteRecord::new();
    record.push_field("");
    record.push_field("value");
    let record_ref = ByteRecordRef::new(&record);
    assert!(!record_ref.is_null_aware());

    // Without NULL awareness, a present-empty field decodes as `None`.
    let empty = <Option<String> as DecodeField<'_>>::decode_field_from_record(&record_ref, 0, "field").expect("decodes");
    assert_eq!(empty, None);

    let present = <Option<String> as DecodeField<'_>>::decode_field_from_record(&record_ref, 1, "field").expect("decodes");
    assert_eq!(present, Some("value".to_owned()));

    // Missing field (beyond the record) is also `None`.
    let missing = <Option<String> as DecodeField<'_>>::decode_field_from_record(&record_ref, 5, "field").expect("decodes");
    assert_eq!(missing, None);
}

#[test]
fn option_decode_distinguishes_null_from_empty_when_null_aware() {
    let record = null_aware_record(&[None, Some(""), Some("value")]);
    let record_ref = ByteRecordRef::new(&record);
    assert!(record_ref.is_null_aware());

    // Explicit NULL decodes to `None`.
    let null_field = <Option<String> as DecodeField<'_>>::decode_field_from_record(&record_ref, 0, "field").expect("decodes");
    assert_eq!(null_field, None);

    // Present-but-empty decodes to `Some(<empty>)`, not `None`.
    let empty_field = <Option<String> as DecodeField<'_>>::decode_field_from_record(&record_ref, 1, "field").expect("decodes");
    assert_eq!(empty_field, Some(String::new()));

    let present = <Option<String> as DecodeField<'_>>::decode_field_from_record(&record_ref, 2, "field").expect("decodes");
    assert_eq!(present, Some("value".to_owned()));

    // Missing field beyond the record is also `None`.
    let missing = <Option<String> as DecodeField<'_>>::decode_field_from_record(&record_ref, 5, "field").expect("decodes");
    assert_eq!(missing, None);
}

#[test]
fn option_numeric_present_empty_is_an_error_when_null_aware() {
    let record = null_aware_record(&[None, Some("")]);
    let record_ref = ByteRecordRef::new(&record);

    // Explicit NULL still decodes to `None` for numeric Options.
    let null_field = <Option<i32> as DecodeField<'_>>::decode_field_from_record(&record_ref, 0, "n").expect("decodes");
    assert_eq!(null_field, None);

    // A present-but-empty numeric field is the underlying type's parse
    // error, not `None`.
    let err = <Option<i32> as DecodeField<'_>>::decode_field_from_record(&record_ref, 1, "n").expect_err("empty is not a valid i32");
    assert_eq!(err.location().field, 1);
}

#[test]
fn encode_visitor_default_visit_null_forwards_to_visit_field() {
    let mut visitor = CollectVisitor::new();
    visitor.visit_null(0, "field").expect("default succeeds");
    assert_eq!(visitor.fields(), &[Vec::<u8>::new()]);
}

#[test]
fn encode_option_none_calls_visit_null() {
    #[derive(Default)]
    struct TrackingVisitor {
        fields: Vec<Option<Vec<u8>>>,
    }
    impl EncodeVisitor for TrackingVisitor {
        fn visit_field(&mut self, _index: usize, _name: &'static str, bytes: &[u8]) -> Result<(), Error> {
            self.fields.push(Some(bytes.to_vec()));
            Ok(())
        }

        fn visit_null(&mut self, _index: usize, _name: &'static str) -> Result<(), Error> {
            self.fields.push(None);
            Ok(())
        }
    }

    let mut visitor = TrackingVisitor::default();
    let none: Option<String> = None;
    none.encode_to(0, "field", &mut visitor).expect("encodes");
    let some: Option<String> = Some("hi".to_owned());
    some.encode_to(1, "field", &mut visitor).expect("encodes");

    assert_eq!(visitor.fields, [None, Some(b"hi".to_vec())]);
}

fn encode_f64(value: f64) -> Vec<u8> {
    let mut visitor = CollectVisitor::new();
    value.encode_to(0, "f", &mut visitor).expect("encodes");
    visitor.into_fields().pop().expect("one field")
}

fn encode_f32(value: f32) -> Vec<u8> {
    let mut visitor = CollectVisitor::new();
    value.encode_to(0, "f", &mut visitor).expect("encodes");
    visitor.into_fields().pop().expect("one field")
}

fn decode_f64(bytes: &[u8]) -> f64 {
    <f64 as DecodeField<'_>>::decode_field(Some(bytes), 0, "f").expect("decodes")
}

fn decode_f32(bytes: &[u8]) -> f32 {
    <f32 as DecodeField<'_>>::decode_field(Some(bytes), 0, "f").expect("decodes")
}

#[test]
fn f64_roundtrips_bit_exact() {
    let values = [
        0.0_f64,
        -0.0,
        1.0,
        -1.0,
        f64::MIN,
        f64::MAX,
        f64::MIN_POSITIVE,
        f64::EPSILON,
        5e-324, // smallest subnormal
        core::f64::consts::PI,
        123_456_789.123_456_79,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for value in values {
        let encoded = encode_f64(value);
        let decoded = decode_f64(&encoded);
        assert_eq!(
            value.to_bits(),
            decoded.to_bits(),
            "f64 {value} encoded as {:?} did not round-trip",
            String::from_utf8_lossy(&encoded)
        );
    }
    let nan_encoded = encode_f64(f64::NAN);
    assert!(
        decode_f64(&nan_encoded).is_nan(),
        "NaN encoded as {:?} did not decode to NaN",
        String::from_utf8_lossy(&nan_encoded)
    );
}

#[test]
fn f32_roundtrips_bit_exact() {
    let values = [
        0.0_f32,
        -0.0,
        1.0,
        -1.0,
        f32::MIN,
        f32::MAX,
        f32::MIN_POSITIVE,
        f32::EPSILON,
        1e-45, // smallest subnormal
        core::f32::consts::PI,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ];
    for value in values {
        let encoded = encode_f32(value);
        let decoded = decode_f32(&encoded);
        assert_eq!(
            value.to_bits(),
            decoded.to_bits(),
            "f32 {value} encoded as {:?} did not round-trip",
            String::from_utf8_lossy(&encoded)
        );
    }
    let nan_encoded = encode_f32(f32::NAN);
    assert!(decode_f32(&nan_encoded).is_nan());
}

macro_rules! check_integer_roundtrip {
    ($ty:ty, $($v:expr),+ $(,)?) => {{
        for value in [$($v),+] {
            let mut visitor = CollectVisitor::new();
            <$ty as EncodeField>::encode_to(&value, 0, "n", &mut visitor).expect("encodes");
            let encoded = visitor.into_fields().pop().expect("one field");
            let decoded =
                <$ty as DecodeField<'_>>::decode_field(Some(&encoded), 0, "n").expect("decodes");
            assert_eq!(
                value, decoded,
                "{} {value} encoded as {:?} did not round-trip",
                stringify!($ty),
                String::from_utf8_lossy(&encoded)
            );
        }
    }};
}

#[test]
fn integers_roundtrip_at_boundaries() {
    check_integer_roundtrip!(i8, i8::MIN, 0, i8::MAX);
    check_integer_roundtrip!(i16, i16::MIN, 0, i16::MAX);
    check_integer_roundtrip!(i32, i32::MIN, 0, i32::MAX);
    check_integer_roundtrip!(i64, i64::MIN, -1, 0, i64::MAX);
    check_integer_roundtrip!(i128, i128::MIN, 0, i128::MAX);
    check_integer_roundtrip!(isize, isize::MIN, 0, isize::MAX);
    check_integer_roundtrip!(u8, 0, u8::MAX);
    check_integer_roundtrip!(u16, 0, u16::MAX);
    check_integer_roundtrip!(u32, 0, u32::MAX);
    check_integer_roundtrip!(u64, 0, u64::MAX);
    check_integer_roundtrip!(u128, 0, u128::MAX);
    check_integer_roundtrip!(usize, 0, usize::MAX);
}

/// Validating the concatenated buffer is not enough on its own. Two fields
/// holding the halves of one multi-byte sequence sit adjacent in that buffer
/// and read as valid UTF-8 there, even though neither field is valid alone.
/// The field-boundary check is what rejects them.
#[test]
fn text_record_rejects_a_multibyte_sequence_split_across_two_fields() {
    let mut br = ByteRecord::new();
    br.push_field(b"\xc3");
    br.push_field(b"\xa9");
    // The bytes concatenate to a well-formed "é".
    let joined: Vec<u8> = br.iter().flatten().copied().collect();
    assert_eq!(str::from_utf8(&joined).expect("valid once joined"), "é");

    let error = TextRecord::try_from(&br).expect_err("a field boundary inside a sequence must be rejected");
    assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)), "{error}");
    assert_eq!(error.location().field, 0, "the first invalid field is named");
}

/// A text record's invariant is that it holds valid UTF-8. A parse that fails
/// partway can have already laid bytes down in it, so the record must be
/// emptied before the error is returned rather than left holding a fragment.
#[test]
fn a_failed_parse_leaves_the_text_record_empty() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(
        b"kept\n\"unterminated",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None),
    )?;

    let mut record = TextRecord::new();
    let mut line = parser.next_line()?.expect("the first record");
    line.read_text_record_into(&mut record)?;
    assert_eq!(record.get(0), Some("kept"));

    let mut line = parser.next_line()?.expect("the unterminated record");
    let _ = line
        .read_text_record_into(&mut record)
        .expect_err("the quoted field is never closed");
    assert!(record.is_empty(), "the fragment must not survive the error");
    Ok(())
}

/// Compare `nth`, `count` and `last` with the provided methods of an iterator
/// that has only `next`, from every start position and for every skip, before,
/// at and past the end.
fn assert_skips_match_next<I>(make: impl Fn() -> I, fields: usize)
where
    I: ExactSizeIterator,
    I::Item: PartialEq + std::fmt::Debug,
{
    let next_only = |mut iter: I, advanced: usize| {
        for _ in 0..advanced {
            iter.next();
        }
        std::iter::from_fn(move || iter.next())
    };
    let advanced_by = |advanced: usize| {
        let mut iter = make();
        for _ in 0..advanced {
            iter.next();
        }
        iter
    };
    for advanced in 0..=fields + 1 {
        for n in (0..=fields + 1).chain([usize::MAX]) {
            let mut fast = advanced_by(advanced);
            let mut slow = next_only(make(), advanced);
            assert_eq!(fast.nth(n), slow.nth(n), "advanced={advanced} n={n}");
            let remaining = fast.len();
            let rest: Vec<_> = fast.collect();
            assert_eq!(rest.len(), remaining, "advanced={advanced} n={n}");
            assert_eq!(rest, slow.collect::<Vec<_>>(), "advanced={advanced} n={n}");
        }
        assert_eq!(
            advanced_by(advanced).count(),
            next_only(make(), advanced).count(),
            "advanced={advanced}"
        );
        assert_eq!(
            advanced_by(advanced).last(),
            next_only(make(), advanced).last(),
            "advanced={advanced}"
        );
    }
}

#[test]
fn record_iterators_skip_count_and_last_like_repeated_next() {
    let fields = ["a", "", "ccc", "dd"];
    let bytes: ByteRecord = fields.into_iter().collect();
    let text: TextRecord = fields.into_iter().collect();
    assert_skips_match_next(|| bytes.iter(), fields.len());
    assert_skips_match_next(|| bytes.clone().into_iter(), fields.len());
    assert_skips_match_next(|| text.iter(), fields.len());
    assert_skips_match_next(|| text.clone().into_iter(), fields.len());

    let empty = ByteRecord::new();
    assert_skips_match_next(|| empty.iter(), 0);
    assert_skips_match_next(|| empty.clone().into_iter(), 0);
}

use core::fmt::Debug;
use core::num::{IntErrorKind, ParseIntError};
use std::hash::{Hash, Hasher};
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

#[cfg(feature = "compact_str")]
use compact_str::CompactString;

// ══════════════════════════════════════════════════════════════════════════════
// ByteRecord — iteration, mutation, and conversion errors
// ══════════════════════════════════════════════════════════════════════════════

/// Every `IntoIterator` form the type offers has to work in a `for` loop,
/// which is the position the trait exists to serve.
#[test]
fn every_iteration_form_drives_a_for_loop() {
    let mut record = ByteRecord::new();
    record.push_field("a");
    record.push_field("b");

    let mut borrowed = Vec::new();
    for field in &record {
        borrowed.push(field.to_vec());
    }

    let mut owned = Vec::new();
    for field in record {
        owned.push(field);
    }

    assert_eq!(borrowed, owned);
    assert_eq!(owned, vec![b"a".to_vec(), b"b".to_vec()]);
}

#[test]
fn byte_record_additional_methods() {
    let mut record = ByteRecord::new();
    record.push_field("foo");
    record.shrink_to_fit();
    assert!(!record.set_field(10, "bar")); // index out of bounds
    assert!(record.set_field(0, "baz")); // equal length
    assert!(record.set_field(0, "longer_than_before")); // different length
    assert_eq!(record.get(0), Some(b"longer_than_before".as_slice()));
}

fn located_record() -> ByteRecord {
    let mut record: ByteRecord = [b"abc".as_slice(), b"def"].into_iter().collect();
    record.set_location(100..120, 9);
    record
}

#[test]
fn no_op_mutations_preserve_source_metadata() {
    let mut record = located_record();
    record.truncate(record.len());
    assert_eq!(record.byte_range(), 100..120);
    assert_eq!(record.index(), 9);

    assert!(!record.set_field(record.len(), b"missing"));
    assert!(!record.set_null(record.len()));
    assert_eq!(record.byte_range(), 100..120);
    assert_eq!(record.index(), 9);
}

#[test]
fn conversion_errors_retain_the_requested_field_index() {
    let mut utf8 = ByteRecord::new();
    utf8.push_field(b"valid");
    utf8.push_field(b"\xFF");
    assert_eq!(utf8.get_str(1).expect_err("invalid UTF-8").location().field, 1);

    let mut number = ByteRecord::new();
    number.push_field(b"10");
    number.push_field(b"not-a-number");
    assert_eq!(number.parse::<u64>(1).expect_err("invalid integer").location().field, 1);

    let mut boolean = ByteRecord::new();
    boolean.push_field(b"true");
    boolean.push_field(b"not-a-bool");
    assert_eq!(boolean.parse_from_str::<bool>(1).expect_err("invalid boolean").location().field, 1);
}

#[test]
fn borrowed_and_owned_iterators_report_exact_remaining_lengths() {
    let record: ByteRecord = [b"a".as_slice(), b"bc".as_slice(), b"".as_slice(), b"d".as_slice()]
        .into_iter()
        .collect();

    let mut borrowed = record.iter();
    assert_eq!(borrowed.size_hint(), (4, Some(4)));
    assert_eq!(borrowed.len(), 4);
    assert_eq!(borrowed.next(), Some(b"a".as_slice()));
    assert_eq!(borrowed.size_hint(), (3, Some(3)));
    assert_eq!(borrowed.next(), Some(b"bc".as_slice()));
    assert_eq!(borrowed.next(), Some(b"".as_slice()));
    assert_eq!(borrowed.len(), 1);
    assert_eq!(borrowed.next(), Some(b"d".as_slice()));
    assert_eq!(borrowed.size_hint(), (0, Some(0)));
    assert_eq!(borrowed.next(), None);

    let mut owned = record.into_iter();
    assert_eq!(owned.size_hint(), (4, Some(4)));
    assert_eq!(owned.next(), Some(b"a".to_vec()));
    assert_eq!(owned.len(), 3);
    assert_eq!(owned.next(), Some(b"bc".to_vec()));
    assert_eq!(owned.next(), Some(Vec::new()));
    assert_eq!(owned.size_hint(), (1, Some(1)));
    assert_eq!(owned.next(), Some(b"d".to_vec()));
    assert_eq!(owned.size_hint(), (0, Some(0)));
    assert_eq!(owned.next(), None);
}

// ══════════════════════════════════════════════════════════════════════════════
// TextRecord — hashing, capacity, iteration, and conversion
// ══════════════════════════════════════════════════════════════════════════════

#[derive(Default)]
struct WriteCounter(usize);

impl Hasher for WriteCounter {
    fn finish(&self) -> u64 {
        self.0 as u64
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0 += bytes.len().max(1);
    }
}

#[test]
fn hashing_delegates_to_the_record_storage() {
    let record = TextRecord::from(vec!["alpha".to_owned(), "beta".to_owned()]);
    let mut hasher = WriteCounter::default();
    record.hash(&mut hasher);
    assert!(hasher.finish() > 0);
}

#[test]
fn reserve_shrink_and_extend_hints_control_capacity_directly() {
    struct HintOnly;
    impl Iterator for HintOnly {
        type Item = &'static str;

        fn next(&mut self) -> Option<Self::Item> {
            None
        }

        fn size_hint(&self) -> (usize, Option<usize>) {
            (9, Some(9))
        }
    }

    let mut record = TextRecord::new();
    record.reserve(7, 101);
    assert!(record.field_capacity() >= 7);
    assert!(record.byte_capacity() >= 101);

    let mut shrink = TextRecord::with_capacity(32, 256);
    shrink.push_field("x");
    shrink.shrink_to_fit();
    assert!(shrink.field_capacity() < 32);
    assert!(shrink.byte_capacity() < 256);

    let mut hinted = TextRecord::new();
    hinted.extend(HintOnly);
    assert!(hinted.is_empty());
    assert!(hinted.field_capacity() >= 9);
    assert_eq!(hinted.byte_capacity(), 0);
}

#[test]
fn borrowed_and_owned_iterators_report_every_exact_remaining_bound() {
    let record = TextRecord::from(vec!["a".to_owned(), "bb".to_owned(), "ccc".to_owned()]);
    let mut borrowed = record.iter();
    assert_eq!(borrowed.size_hint(), (3, Some(3)));
    assert_eq!(borrowed.next(), Some("a"));
    assert_eq!(borrowed.size_hint(), (2, Some(2)));
    assert_eq!(borrowed.next(), Some("bb"));
    assert_eq!(borrowed.next(), Some("ccc"));
    assert_eq!(borrowed.next(), None);
    assert_eq!(borrowed.size_hint(), (0, Some(0)));

    let mut owned = record.into_iter();
    assert_eq!(owned.size_hint(), (3, Some(3)));
    assert_eq!(owned.next().as_deref(), Some("a"));
    assert_eq!(owned.size_hint(), (2, Some(2)));
    assert_eq!(owned.next().as_deref(), Some("bb"));
    assert_eq!(owned.next().as_deref(), Some("ccc"));
    assert_eq!(owned.next(), None);
    assert_eq!(owned.size_hint(), (0, Some(0)));
}

/// A multi-byte UTF-8 sequence split across a field boundary must still
/// be rejected as invalid in each half, proving the fused whole-buffer
/// check carries the char-boundary guard: without it, the two halves
/// concatenate into a valid `€` (E2 82 AC) and would wrongly pass through
/// unmodified instead of being replaced with `U+FFFD`.
#[test]
fn lossy_conversion_rejects_a_multibyte_sequence_split_across_fields() {
    let mut bytes = ByteRecord::new();
    bytes.push_field(&[0xE2, 0x82][..]);
    bytes.push_field(&[0xAC][..]);

    let text = TextRecord::from_byte_record_lossy(bytes);
    assert_eq!(text.get(0), Some("\u{FFFD}"));
    assert_eq!(text.get(1), Some("\u{FFFD}"));
}

/// Every `IntoIterator` form the type offers has to work in a `for` loop,
/// which is the position the trait exists to serve.
#[test]
fn every_text_record_iteration_form_drives_a_for_loop() {
    let mut record = TextRecord::new();
    record.push_field("a");
    record.push_field("b");

    let mut borrowed = Vec::new();
    for field in &record {
        borrowed.push(field.to_owned());
    }

    let mut owned = Vec::new();
    for field in record {
        owned.push(field);
    }

    assert_eq!(borrowed, owned);
    assert_eq!(owned, vec!["a".to_owned(), "b".to_owned()]);
}

#[test]
fn borrowed_byte_conversion_preserves_fields_and_source_metadata() {
    let mut bytes = ByteRecord::new();
    bytes.push_field(b"alpha");
    bytes.push_null();
    bytes.push_field(b"omega");
    bytes.set_location(30..50, 11);

    let text = TextRecord::try_from(&bytes).expect("valid UTF-8");
    assert_eq!(text.iter().collect::<Vec<_>>(), ["alpha", "", "omega"]);
    assert_eq!(text.is_null(1), Some(true));
    assert_eq!(text.byte_range(), 30..50);
    assert_eq!(text.index(), 11);
}

// ══════════════════════════════════════════════════════════════════════════════
// Record — field access and iterator bounds
// ══════════════════════════════════════════════════════════════════════════════

/// Parse every record as data, bypassing the default header policy.
fn unheaded_parser(input: &str) -> SliceReader<'_> {
    SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options")
}

#[test]
fn record_fields_and_iterator_bounds_are_exact() {
    let mut parser = unheaded_parser("a,bb,ccc\n");
    let mut line = parser.next_line().expect("line parses").expect("one line");
    let record = line.record().expect("record parses");

    assert_eq!(record.len(), 3);
    assert_eq!(record.get(0), Some(b"a".as_slice()));
    assert_eq!(record.get(1), Some(b"bb".as_slice()));
    assert_eq!(record.get(2), Some(b"ccc".as_slice()));
    assert_eq!(record.get(3), None);

    let mut fields = record.iter();
    assert_eq!(fields.size_hint(), (3, Some(3)));
    assert_eq!(fields.next(), Some(b"a".as_slice()));
    assert_eq!(fields.size_hint(), (2, Some(2)));
    assert_eq!(fields.next(), Some(b"bb".as_slice()));
    assert_eq!(fields.next(), Some(b"ccc".as_slice()));
    assert_eq!(fields.next(), None);
    assert_eq!(fields.size_hint(), (0, Some(0)));
}

// ══════════════════════════════════════════════════════════════════════════════
// FormatOptions — Debug rendering and coherence
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn debug_reports_the_parsing_behavior_and_omits_the_spelling_hint() {
    let rendered = format!("{:?}", FormatOptions::CSV);
    assert!(rendered.starts_with("FormatOptions {"), "{rendered}");
    // Every field that describes how the format parses must be present.
    for field in [
        "dialect",
        "trim",
        "blank_records",
        "read_bom",
        "write_bom",
        "syntax",
        "nulls",
        "quoting",
        "skip_initial_space",
    ] {
        assert!(rendered.contains(field), "missing `{field}` in {rendered}");
    }
    // `tag` records how the value was named, not how it parses.
    assert!(!rendered.contains("tag"), "{rendered}");

    #[cfg(feature = "multibyte")]
    {
        let _opt = FormatOptions::new().record_ending_sequence(b"");
    }
}

#[test]
fn invalidity_forwards_the_dialects_own_verdict() {
    assert!(FormatOptions::CSV.invalidity().is_none());
    // A delimiter cannot also be the quote byte.
    assert!(FormatOptions::CSV.delimiter(b'"').invalidity().is_some());
}

#[test]
fn every_builtin_is_coherent() {
    for format in [
        FormatOptions::CSV,
        FormatOptions::TSV,
        FormatOptions::SEMICOLON,
        FormatOptions::PIPE,
        FormatOptions::BACKSLASH_CSV,
        FormatOptions::BACKSLASH_TSV,
        FormatOptions::COMMENTED_CSV,
        FormatOptions::TRIMMED_CSV,
        FormatOptions::PYTHON_CSV,
        FormatOptions::PYTHON_ESCAPED,
        FormatOptions::RFC4180,
        FormatOptions::EXCEL,
        FormatOptions::POSTGRES_COPY_CSV,
        FormatOptions::MYSQL,
    ] {
        assert_eq!(format.invalidity(), None, "{format:?}");
    }
}

// ══════════════════════════════════════════════════════════════════════════════
// DecodeField and DecodeRecord
// ══════════════════════════════════════════════════════════════════════════════

struct CustomField(u32);
impl<'record> DecodeField<'record> for CustomField {
    fn decode_field(bytes: Option<&'record [u8]>, index: usize, name: &'static str) -> Result<Self, Error> {
        let val = u32::decode_field(bytes, index, name)?;
        Ok(Self(val))
    }
}

fn assert_field_error(error: &Error, index: usize, name: &'static str) {
    assert_eq!(error.location().field, index);
    assert_eq!(error.field_name(), Some(name));
}

#[test]
fn test_decode_field_into_from_record() {
    let mut direct = b"stale".to_vec();
    direct
        .decode_field_into(Some(b"fresh"), 0, "bytes_field")
        .expect("decodes bytes directly");
    assert_eq!(direct, b"fresh");

    let mut rec = ByteRecord::new();
    rec.push_field(b"bytes_field");
    rec.push_field(b"str_field");
    rec.push_field(b"123");

    let r = ByteRecordRef::new(&rec);

    let mut v = b"stale".to_vec();
    v.decode_field_into_from_record(&r, 0, "bytes_field").expect("decodes bytes");
    assert_eq!(v, b"bytes_field");

    let mut s = String::new();
    s.decode_field_into_from_record(&r, 1, "str_field").expect("decodes str");
    assert_eq!(s, "str_field");

    let custom = CustomField::decode_field_from_record(&r, 2, "custom").expect("decodes custom");
    assert_eq!(custom.0, 123);

    let mut custom_target = CustomField(0);
    custom_target
        .decode_field_into(Some(b"456"), 2, "custom")
        .expect("decodes into custom");
    assert_eq!(custom_target.0, 456);

    custom_target
        .decode_field_into_from_record(&r, 2, "custom")
        .expect("decodes into custom from record");
    assert_eq!(custom_target.0, 123);

    // Error branches for default decode_field_into and decode_field_into_from_record
    assert!(custom_target.decode_field_into(Some(b"not_a_number"), 2, "custom").is_err());
    let mut bad_rec = ByteRecord::new();
    bad_rec.push_field(b"not_a_number");
    let bad_r = ByteRecordRef::new(&bad_rec);
    assert!(custom_target.decode_field_into_from_record(&bad_r, 0, "custom").is_err());

    let mut s_err = String::new();
    assert!(s_err.decode_field_into(Some(b"\xff\xff"), 0, "bad").is_err());
}

#[test]
fn record_based_owned_string_errors_preserve_the_requested_index() {
    let mut record = ByteRecord::new();
    record.push_field(b"valid");
    record.push_field(b"\xff");
    let record = ByteRecordRef::new(&record);

    let mut owned = String::new();
    let error = owned.decode_field_into_from_record(&record, 1, "owned").expect_err("invalid UTF-8");
    assert_field_error(&error, 1, "owned");

    #[cfg(feature = "compact_str")]
    {
        let mut compact = CompactString::default();
        let error = compact
            .decode_field_into_from_record(&record, 1, "compact")
            .expect_err("invalid UTF-8");
        assert_field_error(&error, 1, "compact");
    }
}

#[test]
#[cfg(feature = "compact_str")]
fn test_decode_compact_str() {
    let mut rec = ByteRecord::new();
    rec.push_field(b"bytes_field");
    rec.push_field(b"str_field");
    let r = ByteRecordRef::new(&rec);

    let mut cs = CompactString::default();
    cs.decode_field_into_from_record(&r, 1, "str_field").expect("decodes compact str");
    assert_eq!(cs, "str_field");

    let mut cs_err = CompactString::default();
    assert!(cs_err.decode_field_into(Some(b"\xff\xff"), 0, "bad").is_err());
}

#[test]
fn mapped_records_forward_null_awareness_without_inventing_it() {
    let mut plain = ByteRecord::new();
    plain.push_field(b"value");
    let plain = ByteRecordRef::new(&plain);
    let mapped = MappedRecord::new(&plain, &[0]);
    assert!(!mapped.is_null_aware());
    assert!(!mapped.is_field_null(0));

    let mut nullable = ByteRecord::new();
    nullable.push_null();
    let nullable = ByteRecordRef::new(&nullable);
    let mapped = MappedRecord::new(&nullable, &[0]);
    assert!(mapped.is_null_aware());
    assert!(mapped.is_field_null(0));
}

// ══════════════════════════════════════════════════════════════════════════════
// FromBytes — error cases and differential check against std
// ══════════════════════════════════════════════════════════════════════════════

#[test]
fn parse_integers_error_cases() {
    assert_eq!(u32::from_bytes(b"12a"), Err(ErrorKind::InvalidDigit));
    assert_eq!(i32::from_bytes(b"-12a"), Err(ErrorKind::InvalidDigit));
    assert_eq!(i32::from_bytes(b"+12a"), Err(ErrorKind::InvalidDigit));
    assert_eq!(u8::from_bytes(b"999"), Err(ErrorKind::OutOfRange));
    assert_eq!(i8::from_bytes(b"-999"), Err(ErrorKind::OutOfRange));
    assert_eq!(u32::from_bytes(b""), Err(ErrorKind::EmptyField));
    assert_eq!(i32::from_bytes(b"-"), Err(ErrorKind::InvalidDigit));
    assert_eq!(i32::from_bytes(b"+"), Err(ErrorKind::InvalidDigit));

    assert_eq!(char::from_bytes(b"x"), Ok('x'));
    char::from_bytes(b"xyz").unwrap_err();
    char::from_bytes(b"\xff").unwrap_err();
    String::from_bytes(b"\xff").unwrap_err();
    Ipv4Addr::from_bytes(b"\xff").unwrap_err();
    assert_eq!(IpAddr::from_bytes(b"127.0.0.1"), Ok("127.0.0.1".parse().unwrap()));
    assert_eq!(Ipv4Addr::from_bytes(b"127.0.0.1"), Ok("127.0.0.1".parse().unwrap()));
    assert_eq!(Ipv6Addr::from_bytes(b"::1"), Ok("::1".parse().unwrap()));
    assert_eq!(SocketAddr::from_bytes(b"127.0.0.1:8080"), Ok("127.0.0.1:8080".parse().unwrap()));
    assert_eq!(SocketAddrV4::from_bytes(b"127.0.0.1:8080"), Ok("127.0.0.1:8080".parse().unwrap()));
    assert_eq!(SocketAddrV6::from_bytes(b"[::1]:8080"), Ok("[::1]:8080".parse().unwrap()));
    assert_eq!(Option::<u32>::from_bytes(b""), Ok(None));
    assert_eq!(Option::<u32>::from_bytes(b"42"), Ok(Some(42)));
    assert_eq!(Vec::<u8>::from_bytes(b"bytes"), Ok(b"bytes".to_vec()));
    assert_eq!(String::from_bytes(b"hello"), Ok("hello".to_string()));
    #[cfg(feature = "compact_str")]
    assert_eq!(CompactString::from_bytes(b"hello"), Ok(CompactString::from("hello")));

    // Floats and bool
    assert_eq!(f32::from_bytes(b"1.23"), Ok(1.23));
    assert_eq!(f32::from_bytes(b""), Err(ErrorKind::EmptyField));
    assert_eq!(f32::from_bytes(b"abc"), Err(ErrorKind::InvalidValue));
    assert_eq!(f64::from_bytes(b"1.23"), Ok(1.23));
    assert_eq!(f64::from_bytes(b""), Err(ErrorKind::EmptyField));
    assert_eq!(f64::from_bytes(b"abc"), Err(ErrorKind::InvalidValue));
    assert_eq!(bool::from_bytes(b"true"), Ok(true));
    assert_eq!(bool::from_bytes(b"1"), Ok(true));
    assert_eq!(bool::from_bytes(b"false"), Ok(false));
    assert_eq!(bool::from_bytes(b"0"), Ok(false));
    assert_eq!(bool::from_bytes(b"yes"), Err(ErrorKind::InvalidValue));

    // Remaining integer types
    assert_eq!(u16::from_bytes(b"+42"), Ok(42));
    assert_eq!(u16::from_bytes(b"65535"), Ok(65535));
    assert_eq!(u16::from_bytes(b"65536"), Err(ErrorKind::OutOfRange));
    assert_eq!(u16::from_bytes(b"12a"), Err(ErrorKind::InvalidDigit));
    assert_eq!(u64::from_bytes(b"+42"), Ok(42));
    assert_eq!(u64::from_bytes(b"18446744073709551616"), Err(ErrorKind::OutOfRange));
    assert_eq!(u128::from_bytes(b"+42"), Ok(42));
    assert_eq!(
        u128::from_bytes(b"340282366920938463463374607431768211456"),
        Err(ErrorKind::OutOfRange)
    );
    assert_eq!(usize::from_bytes(b"+42"), Ok(42));
    assert_eq!(usize::from_bytes(b"18446744073709551616"), Err(ErrorKind::OutOfRange));

    assert_eq!(i16::from_bytes(b"+42"), Ok(42));
    assert_eq!(i16::from_bytes(b"-42"), Ok(-42));
    assert_eq!(i16::from_bytes(b"32768"), Err(ErrorKind::OutOfRange));
    assert_eq!(i16::from_bytes(b"-32769"), Err(ErrorKind::OutOfRange));
    assert_eq!(i64::from_bytes(b"+42"), Ok(42));
    assert_eq!(i64::from_bytes(b"-42"), Ok(-42));
    assert_eq!(i64::from_bytes(b"9223372036854775808"), Err(ErrorKind::OutOfRange));
    assert_eq!(i64::from_bytes(b"-9223372036854775809"), Err(ErrorKind::OutOfRange));
    assert_eq!(i128::from_bytes(b"+42"), Ok(42));
    assert_eq!(i128::from_bytes(b"-42"), Ok(-42));
    assert_eq!(
        i128::from_bytes(b"170141183460469231731687303715884105728"),
        Err(ErrorKind::OutOfRange)
    );
    assert_eq!(
        i128::from_bytes(b"-170141183460469231731687303715884105729"),
        Err(ErrorKind::OutOfRange)
    );
    assert_eq!(isize::from_bytes(b"+42"), Ok(42));
    assert_eq!(isize::from_bytes(b"-42"), Ok(-42));
    assert_eq!(isize::from_bytes(b"9223372036854775808"), Err(ErrorKind::OutOfRange));
    assert_eq!(isize::from_bytes(b"-9223372036854775809"), Err(ErrorKind::OutOfRange));
}

/// Bytes that are not digits, chosen to sit next to `0` and `9` on either
/// side and at the ends of the byte range.
const NON_DIGITS: [u8; 12] = [b'/', b':', b'+', b'-', b' ', b'a', 0x00, 0x7F, 0x80, 0xB9, 0xBA, 0xFF];

/// Parse `bytes` through [`str::parse`] as the oracle for the integer
/// parsers, translating its errors into this crate's kinds.
fn std_parse<T>(bytes: &[u8]) -> Result<T, ErrorKind>
where
    T: core::str::FromStr<Err = ParseIntError>,
{
    // Any byte outside ASCII is a non-digit to both parsers, so `x`
    // stands in for it to keep the text valid UTF-8.
    let text: String = bytes
        .iter()
        .map(|&byte| if byte.is_ascii() { char::from(byte) } else { 'x' })
        .collect();
    text.parse().map_err(|error: ParseIntError| match error.kind() {
        IntErrorKind::InvalidDigit => ErrorKind::InvalidDigit,
        IntErrorKind::Empty => ErrorKind::EmptyField,
        IntErrorKind::PosOverflow | IntErrorKind::NegOverflow => ErrorKind::OutOfRange,
        _ => ErrorKind::InvalidValue,
    })
}

fn assert_agrees_with_std<T>(inputs: &[Vec<u8>])
where
    T: FromBytes<Err = ErrorKind> + core::str::FromStr<Err = ParseIntError> + PartialEq + Debug,
{
    for input in inputs {
        assert_eq!(
            T::from_bytes(input),
            std_parse::<T>(input),
            "{} from {:?}",
            core::any::type_name::<T>(),
            input.escape_ascii().to_string(),
        );
    }
}

/// Every range edge of every integer width, one either side of it, and
/// one past `u128::MAX`, as unsigned digit strings.
fn range_edges() -> Vec<String> {
    let magnitudes = [
        u128::from(u8::MAX),
        u128::from(i8::MIN.unsigned_abs()),
        u128::from(u16::MAX),
        u128::from(i16::MIN.unsigned_abs()),
        u128::from(u32::MAX),
        u128::from(i32::MIN.unsigned_abs()),
        u128::from(u64::MAX),
        u128::from(i64::MIN.unsigned_abs()),
        i128::MIN.unsigned_abs(),
        u128::MAX,
    ];
    let mut edges = vec![String::from("340282366920938463463374607431768211456")];
    for magnitude in magnitudes {
        edges.extend([magnitude - 1, magnitude, magnitude.saturating_add(1)].map(|edge| edge.to_string()));
    }
    edges
}

/// The differential inputs: signs, leading zeros, range edges, every length
/// from 1 to 40, a non-digit at each position, and seeded random fields.
fn differential_inputs() -> Vec<Vec<u8>> {
    let mut bodies: Vec<Vec<u8>> = vec![Vec::new()];
    for edge in range_edges() {
        for width in [edge.len(), edge.len() + 1, 20, 40] {
            if width >= edge.len() {
                let mut body = vec![b'0'; width - edge.len()];
                body.extend_from_slice(edge.as_bytes());
                bodies.push(body);
            }
        }
    }

    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed.to_le_bytes()[0]
    };
    for len in 1..=40 {
        let random: Vec<u8> = (0..len).map(|_| b'0' + next() % 10).collect();
        let mut leading_one = vec![b'0'; len];
        leading_one[0] = b'1';
        for digits in [vec![b'9'; len], random] {
            // Miri samples byte classes and positions. Native tests keep the full product.
            for at in 0..len {
                if cfg!(miri) && ![0, len / 2, len - 1].contains(&at) {
                    continue;
                }
                for non_digit in NON_DIGITS {
                    if cfg!(miri) && ![b'/', b':', 0xFF].contains(&non_digit) {
                        continue;
                    }
                    let mut body = digits.clone();
                    body[at] = non_digit;
                    bodies.push(body);
                }
            }
            bodies.push(digits);
        }
        bodies.extend([vec![b'0'; len], leading_one]);
    }
    for _ in 0..common::iterations(2000, 16) {
        let len = next() % 41;
        bodies.push(
            (0..len)
                .map(|_| match next() % 16 {
                    digit @ 0..10 => b'0' + digit,
                    _ => NON_DIGITS[usize::from(next() % 12)],
                })
                .collect(),
        );
    }

    let mut inputs = Vec::with_capacity(bodies.len() * 3);
    for body in bodies {
        for sign in [&b""[..], b"+", b"-"] {
            let mut input = sign.to_vec();
            input.extend_from_slice(&body);
            inputs.push(input);
        }
    }
    inputs
}

#[test]
fn integer_parsers_agree_with_std() {
    let inputs = differential_inputs();
    assert_agrees_with_std::<u8>(&inputs);
    assert_agrees_with_std::<u16>(&inputs);
    assert_agrees_with_std::<u32>(&inputs);
    assert_agrees_with_std::<u64>(&inputs);
    assert_agrees_with_std::<u128>(&inputs);
    assert_agrees_with_std::<usize>(&inputs);
    assert_agrees_with_std::<i8>(&inputs);
    assert_agrees_with_std::<i16>(&inputs);
    assert_agrees_with_std::<i32>(&inputs);
    assert_agrees_with_std::<i64>(&inputs);
    assert_agrees_with_std::<i128>(&inputs);
    assert_agrees_with_std::<isize>(&inputs);
}
