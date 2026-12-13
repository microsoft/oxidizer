// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Encoding and UTF-8 behavior across native and fallback backends.

use coseva_unsafe::bytes::{
    append_csv_field, append_csv_field_prefixed, append_csv_record, append_csv_storage, borrow_utf8, is_ascii, is_valid_utf8,
    is_valid_utf8_non_ascii,
};
use coseva_unsafe::storage::RecordStorage;
use coseva_unsafe::test_support::without_x86_features;

fn csv_field(field: &[u8]) -> Vec<u8> {
    if !field.iter().any(|byte| b",\"\r\n".contains(byte)) {
        return field.to_vec();
    }
    let mut encoded = vec![b'"'];
    for &byte in field {
        encoded.push(byte);
        if byte == b'"' {
            encoded.push(byte);
        }
    }
    encoded.push(b'"');
    encoded
}

#[test]
fn long_records_encode_special_bytes_at_vector_and_tail_boundaries() {
    let check = || {
        for length in [15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 256, 257] {
            let mut cases = vec![
                vec![b'x'; length],
                vec![b'"'; length],
                (0..length).map(|position| if position % 3 == 0 { b'"' } else { b'x' }).collect(),
            ];
            for position in [0, 31, 32, 63, 64, 95, 96, 127, 128, 255, 256] {
                if position < length {
                    for byte in *b",\"\r\n" {
                        let mut field = vec![b'x'; length];
                        field[position] = byte;
                        cases.push(field);
                    }
                }
            }
            for field in cases {
                let encoded = csv_field(&field);
                let fields = [b"first".as_slice(), field.as_slice(), b""];
                let mut storage = RecordStorage::new();
                for value in fields {
                    storage.append_field(value);
                }
                for spare in [0, 2 * length + 64] {
                    let mut expected = b"prefix:first,".to_vec();
                    expected.extend_from_slice(&encoded);
                    expected.extend_from_slice(b",\n");
                    let mut output = Vec::with_capacity(7 + spare);
                    output.extend_from_slice(b"prefix:");
                    append_csv_record(&mut output, &fields);
                    assert_eq!(output, expected, "length={length} spare={spare}");
                    let mut output = Vec::with_capacity(7 + spare);
                    output.extend_from_slice(b"prefix:");
                    append_csv_storage(&mut output, &storage);
                    assert_eq!(output, expected, "length={length} spare={spare}");
                }
                let mut output = b"prefix:".to_vec();
                append_csv_field(&mut output, &field, false);
                assert_eq!(&output[7..], encoded);
                let mut output = b"prefix:".to_vec();
                append_csv_field_prefixed(&mut output, b';', &field);
                assert_eq!(&output[..8], b"prefix:;");
                assert_eq!(&output[8..], encoded);
            }
        }
    };
    check();
    without_x86_features(u8::MAX, check);
}

#[test]
fn scalar_utf8_validation_matches_standard_errors_across_block_boundaries() {
    without_x86_features(u8::MAX, || {
        for length in [0, 1, 7, 14, 15, 16, 31, 32, 33, 63, 64, 65] {
            for suffix in [
                b"\xc2\xa2".as_slice(),
                b"\xe2\x82\xac",
                b"\xf0\x9f\x98\x80",
                b"\xc0\x80",
                b"\xed\xa0\x80",
                b"\xf4\x90\x80\x80",
                b"\xe2\x82",
                b"\xff",
            ] {
                let mut bytes = vec![b'x'; length];
                bytes.extend_from_slice(suffix);
                let expected = std::str::from_utf8(&bytes);
                assert_eq!(borrow_utf8(&bytes), expected);
                assert_eq!(is_valid_utf8(&bytes), expected.is_ok());
                assert_eq!(is_valid_utf8_non_ascii(&bytes), expected.is_ok());
                assert!(!is_ascii(&bytes));
            }
        }
        let ascii = [b'x'; 129];
        assert!(is_ascii(&ascii));
        assert_eq!(borrow_utf8(&ascii), std::str::from_utf8(&ascii));
    });
}

#[cfg(target_arch = "x86_64")]
#[test]
fn escaped_prefixes_preserve_plain_suffixes_when_output_grows() {
    use coseva_unsafe::bytes::append_unquoted_escaped;
    use coseva_unsafe::search::X86_FEAT_AVX2;

    for width in [16usize, 32] {
        let mut plain_suffix = vec![b'"'; 4 * width];
        plain_suffix.resize(6 * width, b'x');
        let mut partial_tail = vec![b'x'; 4 * width + 2];
        partial_tail[..width + 2].fill(b'"');
        partial_tail[3 * width..4 * width].fill(b'"');
        for field in [plain_suffix, partial_tail] {
            let mut expected = b"prefix:".to_vec();
            for &byte in &field {
                if byte == b'"' {
                    expected.push(b'\\');
                }
                expected.push(byte);
            }
            for disabled in [0, X86_FEAT_AVX2] {
                without_x86_features(disabled, || {
                    let mut output = Vec::with_capacity(7 + field.len() + 2 * width);
                    output.extend_from_slice(b"prefix:");
                    append_unquoted_escaped(&mut output, b',', b'"', b'\n', false, b'\\', false, &field);
                    assert_eq!(output, expected, "width={width} disabled={disabled}");
                });
            }
        }
    }
}
