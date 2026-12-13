// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::array;

use super::*;
#[test]
fn decoding_a_header_preserves_high_bytes_and_nondefault_options() {
    let source_len = 0x0807_0605_0403_0201;
    let count = 0x1817_1615_1413_1211;
    let hash = array::from_fn(|i| 0x80 + u8::try_from(i).expect("hash index fits in a byte"));
    for (format, limits) in [
        (FormatOptions::CSV, Limits::DEFAULT),
        (
            FormatOptions::CSV.delimiter(b';').comment(Some(b'#')),
            Limits::new(0x1234, 0x5678, 0x9ABC),
        ),
    ] {
        let encoded = encode_header(source_len, hash, format, limits, count);
        let decoded = decode_header(&encoded).unwrap();
        assert_eq!(decoded.source_len, source_len);
        assert_eq!(decoded.source_hash, hash);
        assert_eq!(decoded.format, format);
        assert_eq!(decoded.limits, limits);
        assert_eq!(decoded.count, count);
    }
}

#[test]
fn unsupported_versions_in_each_high_byte_are_rejected() {
    for byte in 9..12 {
        let mut encoded = encode_header(0, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 0);
        encoded[byte] = 1;
        let error = decode_header(&encoded).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), UNSUPPORTED_INDEX_VERSION);
    }
}

#[test]
fn corrupt_embedded_formats_propagate_the_original_error() {
    let header = encode_header(0, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 0);
    let format_start = 8 + 4 + 8 + HASH_BYTES;
    for (byte, value, kind, message) in [
        (2, 0xFF, ErrorKind::InvalidIndex, "unknown record_ending encoding"),
        (1, b',', ErrorKind::Configuration, "delimiter and quote"),
    ] {
        let mut encoded = header;
        encoded[format_start + byte] = value;
        let error = decode_header(&encoded).err().unwrap();
        assert_eq!(error.kind(), kind);
        assert!(error.to_string().contains(message), "{error}");
    }
}

#[cfg(target_pointer_width = "32")]
#[test]
fn oversized_embedded_limits_propagate_an_invalid_index_error() {
    let limits_start = 8 + 4 + 8 + HASH_BYTES + FORMAT_BYTES;
    for (slot, message) in [
        (0, RECORD_LIMIT_NOT_USIZE),
        (1, FIELD_LIMIT_NOT_USIZE),
        (2, FIELD_COUNT_LIMIT_NOT_USIZE),
    ] {
        let mut encoded = encode_header(0, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 0);
        let start = limits_start + slot * 8;
        encoded[start..start + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        let error = decode_header(&encoded).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn default_format_decoding_advances_exactly_one_format_at_a_nonzero_origin() {
    let mut bytes = vec![0xAA, 0xBB];
    bytes.extend_from_slice(&encode_format(FormatOptions::CSV));
    bytes.extend_from_slice(&0x0807_0605_0403_0201u64.to_le_bytes());
    let mut cursor = Cursor::new(&bytes);
    cursor.take(2).unwrap();
    assert_eq!(decode_format(&mut cursor).unwrap(), FormatOptions::CSV);
    assert_eq!(cursor.u64().unwrap(), 0x0807_0605_0403_0201);
    assert_eq!(cursor.location, bytes.len());
}

#[test]
fn separator_tail_decoding_rejects_bad_lengths_and_nonzero_padding() {
    for (len, padding) in [(u8::try_from(Tail::MAX).unwrap() + 1, None), (0, Some(0)), (1, Some(1))] {
        let mut bytes = vec![0; 1 + Tail::MAX];
        bytes[0] = len;
        if let Some(padding) = padding {
            bytes[1 + padding] = b'x';
        }
        let error = decode_tail(&mut Cursor::new(&bytes)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), "invalid separator tail encoding");
    }
}

#[test]
fn truncated_limits_preserve_the_invalid_index_error_at_each_integer() {
    let bytes = [0x0102u64.to_le_bytes(), 0x0304u64.to_le_bytes(), 0x0506u64.to_le_bytes()].concat();
    for len in [0, 7, 8, 15, 16, 23] {
        let error = decode_limits_slice::<usize>(&bytes[..len]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), INDEX_TRUNCATED);
    }
}

#[test]
fn identity_validation_checks_length_even_when_the_hash_matches() {
    let source = b"same bytes";
    for length in [source.len() as u64 - 1, source.len() as u64 + 1] {
        assert_eq!(
            validate_identity(source.as_slice(), length, hash_bytes(source)).unwrap_err().kind(),
            ErrorKind::SourceMismatch
        );
    }
}

#[test]
fn finalization_reports_an_overflow_before_seeking_to_the_trailer() {
    let mut index = io::Cursor::new(Vec::new());
    let header = encode_header(0, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 0);
    let error = finish_index(&mut index, &header, u64::MAX, [0; CHECKSUM_BYTES]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), INDEX_LENGTH_OVERFLOW);
    assert_eq!(index.into_inner(), header);
}

#[test]
fn parser_construction_does_not_overflow_at_the_largest_source_extent() {
    let location = Location {
        byte: 7,
        line: 3,
        record: 2,
        field: 0,
    };
    let parser = io_parser_at(
        crate::index::test_support::SparseSource::new(u64::MAX),
        u64::MAX,
        FormatOptions::CSV,
        Limits::DEFAULT,
        location,
    )
    .unwrap();
    assert_eq!(parser.location(), location);
}

#[test]
fn narrow_limit_decoding_preserves_each_field_error_through_the_complete_header() {
    for (limits, message) in [
        (Limits::new(256, 4, 5), RECORD_LIMIT_NOT_USIZE),
        (Limits::new(3, 256, 5), FIELD_LIMIT_NOT_USIZE),
        (Limits::new(3, 4, 256), FIELD_COUNT_LIMIT_NOT_USIZE),
    ] {
        let header = encode_header(0, [0; HASH_BYTES], FormatOptions::CSV, limits, 0);
        let error = decode_header_as::<u8>(&header).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn narrow_record_locations_reject_large_offsets_without_losing_the_index_error() {
    assert_eq!(entry_location_as::<u8>(255, 7, 300, 3).unwrap().byte, 255);
    let error = entry_location_as::<u8>(256, 7, 300, 3).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), RECORD_OFFSET_NOT_USIZE);
}
