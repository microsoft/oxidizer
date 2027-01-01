// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Bounded public-API properties for the SIMD byte scanners.

use std::str::from_utf8;
use std::time::Duration;

use http_headers_simd::{
    EmptyMembers, TokenListScan, all_base64_alphabet, as_simple_uri_reference, ascii_str, eq_ignore_ascii_case, find_either,
    find_interesting, is_field_value, is_simple_uri_path, is_token, is_token68, scan_byte_range_set, scan_token_list,
};

const BOUNDED_ITERATIONS: usize = 4_096;
const BOUNDED_TEST_TIME: Duration = Duration::from_millis(400);
const MAX_INPUT_LENGTH: usize = 1_024;

fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn is_simple_uri_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?#".contains(&byte)
}

fn oracle_simple_uri_path(bytes: &[u8]) -> bool {
    if bytes.first() != Some(&b'/') || bytes.get(1) == Some(&b'/') {
        return false;
    }
    let mut hashes = 0_usize;
    for &byte in bytes {
        if !is_simple_uri_byte(byte) {
            return false;
        }
        if byte == b'#' {
            hashes += 1;
            if hashes > 1 {
                return false;
            }
        }
    }
    true
}

fn oracle_token_list(bytes: &[u8], empty: EmptyMembers) -> TokenListScan {
    let mut saw_member = false;
    let mut saw_empty = false;
    for member in bytes.split(|byte| *byte == b',') {
        let trimmed = trim_ows(member);
        if trimmed.is_empty() {
            saw_empty = true;
        } else if trimmed.iter().copied().all(is_tchar) {
            saw_member = true;
        } else {
            return TokenListScan::Rejected;
        }
    }
    if !saw_member {
        if empty == EmptyMembers::Reject && bytes.contains(&b',') {
            TokenListScan::Rejected
        } else {
            TokenListScan::Empty
        }
    } else if saw_empty && empty == EmptyMembers::Reject {
        TokenListScan::Rejected
    } else {
        TokenListScan::Members
    }
}

fn oracle_valid_byte_range_set(bytes: &[u8]) -> bool {
    let mut saw_member = false;
    for member in bytes.split(|byte| *byte == b',') {
        let trimmed = trim_ows(member);
        if trimmed.is_empty() {
            continue;
        }
        let Some(dash) = trimmed.iter().position(|byte| *byte == b'-') else {
            return false;
        };
        let left = &trimmed[..dash];
        let right = &trimmed[dash + 1..];
        if !left.iter().all(u8::is_ascii_digit) || !right.iter().all(u8::is_ascii_digit) {
            return false;
        }
        match (left.is_empty(), right.is_empty()) {
            (true, true) => return false,
            (true, false) | (false, true) => {}
            (false, false) => {
                let Ok(first) = from_utf8(left).ok().and_then(|s| s.parse::<u128>().ok()).ok_or(()) else {
                    return false;
                };
                let Ok(last) = from_utf8(right).ok().and_then(|s| s.parse::<u128>().ok()).ok_or(()) else {
                    return false;
                };
                if first > last {
                    return false;
                }
            }
        }
        saw_member = true;
    }
    saw_member
}

fn trim_ows(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|byte| !matches!(byte, b' ' | b'\t')).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\t'))
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

#[test]
#[cfg_attr(miri, ignore = "Bolero corpus replay requires filesystem access unavailable under Miri isolation")]
fn public_scanners_match_scalar_oracles() {
    bolero::check!()
        .with_iterations(BOUNDED_ITERATIONS)
        .with_test_time(BOUNDED_TEST_TIME)
        .with_type::<(Vec<u8>, Vec<u8>)>()
        .for_each(|(left, right)| {
            let left = &left[..left.len().min(MAX_INPUT_LENGTH)];
            let right = &right[..right.len().min(MAX_INPUT_LENGTH)];

            let token = !left.is_empty() && left.iter().copied().all(is_tchar);
            let token68_data_end = left.iter().position(|byte| *byte == b'=').unwrap_or(left.len());
            let token68 = token68_data_end != 0
                && left[..token68_data_end]
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(byte))
                && left[token68_data_end..].iter().all(|byte| *byte == b'=');
            let field_value = left.iter().copied().all(|byte| byte == b'\t' || byte >= b' ' && byte != 0x7f);
            let equal = left.len() == right.len() && left.iter().zip(right).all(|(left, right)| left.eq_ignore_ascii_case(right));
            let interesting = left.iter().position(|byte| b",;\"\\ \t".contains(byte));
            let first = right.first().copied().unwrap_or(b',');
            let second = right.get(1).copied().unwrap_or(b';');
            let either = left.iter().position(|byte| *byte == first || *byte == second);
            let base64 = left.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'));
            let ascii = left.is_ascii().then(|| from_utf8(left).unwrap());
            let simple_path = oracle_simple_uri_path(left);

            assert_eq!(is_token(left), token);
            assert_eq!(is_token68(left), token68);
            assert_eq!(is_field_value(left), field_value);
            assert_eq!(eq_ignore_ascii_case(left, right), equal);
            assert_eq!(find_interesting(left), interesting);
            assert_eq!(find_either(left, first, second), either);
            assert_eq!(all_base64_alphabet(left), base64);
            assert_eq!(ascii_str(left), ascii);
            assert_eq!(is_simple_uri_path(left), simple_path);

            if let Some(uri) = as_simple_uri_reference(left) {
                assert_eq!(uri.as_bytes(), left);
                assert!(left.is_ascii());
            } else {
                assert!(!simple_path);
            }

            for empty in [EmptyMembers::Skip, EmptyMembers::Reject] {
                assert_eq!(scan_token_list(left, empty), oracle_token_list(left, empty));
            }

            for offset in [0, left.len() / 2, left.len()] {
                if scan_byte_range_set(left, offset) {
                    assert!(oracle_valid_byte_range_set(&left[offset..]));
                }
            }
        });
}

#[test]
fn scanner_boundary_regression_seeds() {
    for length in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, MAX_INPUT_LENGTH] {
        let mut bytes = vec![b'a'; length];
        assert_eq!(is_token(&bytes), length != 0);
        assert_eq!(is_token68(&bytes), length != 0);
        assert!(is_field_value(&bytes));
        assert_eq!(find_interesting(&bytes), None);

        if let Some(last) = bytes.last_mut() {
            *last = b';';
            assert!(!is_token(&bytes));
            assert_eq!(find_interesting(&bytes), Some(length - 1));
        }
    }

    // Zero-length suffix ranges are syntactically valid per RFC 9110 §14.1.2
    // and accepted by `scan_byte_range_set` on lines of at least 8 bytes; the
    // oracle must agree so bolero fuzzing does not false-fail on `-0`.
    assert!(scan_byte_range_set(b"bytes=-0", b"bytes=".len()));
    assert!(oracle_valid_byte_range_set(b"-0"));
    assert!(scan_byte_range_set(b"bytes=0-1,-0", b"bytes=".len()));
    assert!(oracle_valid_byte_range_set(b"0-1,-0"));
    assert!(oracle_valid_byte_range_set(b"-00"));
}
