// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_headers_simd::find_either;

use super::super::{invalid_syntax, trim_ows as header_trim_ows};
use crate::source::FieldLines;
use crate::{DecodeError, DecodeErrorKind, FieldName, FieldValue, FieldValueRef};

pub(super) fn encode_fixed_base64(input: &[u8]) -> FieldValue {
    if input.len() <= 24 {
        let mut stack = [0_u8; 32];
        let written = STANDARD
            .encode_slice(input, &mut stack)
            .expect("up to 24 bytes always encode into at most 32 base64 bytes");
        return FieldValue::from_validated_bytes(&stack[..written], false);
    }
    FieldValue::try_from(STANDARD.encode(input)).expect("the standard base64 alphabet is always a valid field value")
}

fn base64_encoded_length(decoded_length: usize) -> Option<usize> {
    decoded_length.checked_add(2).and_then(|length| (length / 3).checked_mul(4))
}

#[expect(
    clippy::inline_always,
    reason = "specializing per call site folds the constant lengths into the scan"
)]
#[inline(always)]
pub(super) fn validate_canonical_base64(bytes: &[u8], decoded_length: usize, name: &'static FieldName) -> Result<(), DecodeError> {
    let encoded_length = base64_encoded_length(decoded_length).ok_or_else(|| DecodeError::new(name, DecodeErrorKind::InvalidNumber))?;
    let padding = (3 - decoded_length % 3) % 3;
    if bytes.len() != encoded_length {
        return Err(invalid_syntax(name));
    }
    let data_end = encoded_length - padding;
    let (data, pad) = bytes.split_at(data_end);
    if !http_headers_simd::all_base64_alphabet(data) || !all_padding(pad) {
        return Err(invalid_syntax(name));
    }
    let canonical_tail = if padding == 0 {
        true
    } else if padding == 1 {
        data.last().is_some_and(|byte| is_canonical_tail_pad1(*byte))
    } else {
        data.last().is_some_and(|byte| is_canonical_tail_pad2(*byte))
    };
    if canonical_tail { Ok(()) } else { Err(invalid_syntax(name)) }
}

/// Lets the nonce's two padding bytes use one fixed-width comparison.
#[expect(
    clippy::inline_always,
    reason = "specializing per call site folds the constant lengths into the scan"
)]
#[inline(always)]
fn all_padding(bytes: &[u8]) -> bool {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "The fallback OR-fold checks that every byte is equals, which is exactly the fixed two-byte equality for length two")]
    if bytes.len() == 2 {
        bytes == b"=="
    } else {
        bytes.iter().fold(0_u8, |differs, byte| differs | (byte ^ b'=')) == 0
    }
}

/// Classifies every byte as a canonical final data character.
///
/// Bit zero is set when the byte may end a run padded with a single `=`, and
/// bit one when it may end a run padded with two. The table is derived from
/// [`base64_sextet`], so a probe is exactly the arithmetic test it replaces
/// while costing one load rather than a shift-and-mask chain.
static CANONICAL_TAIL: [u8; 256] = canonical_tail_table();

const fn canonical_tail_table() -> [u8; 256] {
    let mut table = [0_u8; 256];
    let mut byte = 0_u8;
    loop {
        if let Some(sextet) = base64_sextet(byte) {
            if sextet.trailing_zeros() >= 2 {
                table[byte as usize] |= 1;
            }
            if sextet.trailing_zeros() >= 4 {
                table[byte as usize] |= 2;
            }
        }
        if byte == u8::MAX {
            return table;
        }
        byte += 1;
    }
}

/// Accepts the last data character of a run padded with a single `=`.
///
/// One pad character means the final sextet carries only two significant
/// bits beyond the byte boundary, so the encoding is canonical exactly when
/// the low two bits of the sextet are clear.
#[inline]
fn is_canonical_tail_pad1(byte: u8) -> bool {
    CANONICAL_TAIL[usize::from(byte)] & 1 != 0
}

/// Accepts the last data character of a run padded with two `=`.
///
/// Two pad characters leave only two significant bits in the final sextet, so
/// the encoding is canonical exactly when the low four bits are clear.
#[inline]
fn is_canonical_tail_pad2(byte: u8) -> bool {
    CANONICAL_TAIL[usize::from(byte)] & 2 != 0
}

const fn base64_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(super) fn validate_bare_list(
    values: &FieldLines<'_>,
    accepts_bare_item: fn(&[u8]) -> bool,
    validate_item: fn(&[u8]) -> Result<(), DecodeError>,
) -> Result<(), DecodeError> {
    values.validate_list_item_limit(b',', true)?;
    for value in values.repeated() {
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "The complete list parser validates the same retained values; bare recognition only avoids redundant splitting and validation")]
        if !accepts_bare_item(value.as_bytes()) {
            let mut validate_item = validate_item;
            return validate_list_after_budget(values, &mut validate_item);
        }
    }
    Ok(())
}

/// Validates every comma-delimited member of a header's field lines.
///
/// Quoting only ever affects where members start and end, so members holding
/// no quote or backslash are split by a tight scan that needs no per-item
/// iterator state. On the first quoted member, the delimiter-aware scan
/// resumes at that member and continues through the remaining field lines.
pub(super) fn validate_list(
    values: &FieldLines<'_>,
    validate_item: &mut dyn FnMut(&[u8]) -> Result<(), DecodeError>,
) -> Result<(), DecodeError> {
    values.validate_list_item_limit(b',', true)?;
    validate_list_after_budget(values, validate_item)
}

/// Validates every comma-delimited member of a header's field lines after the
/// caller has already enforced the comma list-item budget.
// Kept out of line so the cold multi-line/quoted fallback is not duplicated
// into the three hot fast-path callers (`validate_bare_list`, `validate_list`,
// and `SecWebSocketExtensions` decoding).
#[inline(never)]
pub(super) fn validate_list_after_budget(
    values: &FieldLines<'_>,
    validate_item: &mut dyn FnMut(&[u8]) -> Result<(), DecodeError>,
) -> Result<(), DecodeError> {
    let mut present = false;
    let mut lines = values.repeated().enumerate();
    while let Some((value_index, value)) = lines.next() {
        let mut item_start = 0_usize;
        for raw_item in value.as_bytes().split(|byte| *byte == b',') {
            if find_either(raw_item, b'"', b'\\').is_some() {
                validate_quoted_line(
                    values.name(),
                    &value.as_bytes()[item_start..],
                    Some(value_index),
                    validate_item,
                    &mut present,
                )?;
                for (value_index, value) in lines {
                    validate_quoted_line(values.name(), value.as_bytes(), Some(value_index), validate_item, &mut present)?;
                }
                return Ok(());
            }
            let item = trim_ows(raw_item);
            if !item.is_empty() {
                validate_item(item)?;
                present = true;
            }
            item_start += raw_item.len() + 1;
        }
    }
    if present {
        Ok(())
    } else {
        Err(DecodeError::new(values.name(), DecodeErrorKind::MissingValue))
    }
}

#[inline(never)]
fn validate_quoted_line(
    name: &'static FieldName,
    bytes: &[u8],
    value_index: Option<usize>,
    validate_item: &mut dyn FnMut(&[u8]) -> Result<(), DecodeError>,
    present: &mut bool,
) -> Result<(), DecodeError> {
    let mut start = 0_usize;
    let mut position = 0_usize;
    let mut quoted = false;
    let mut escaped = false;
    while position < bytes.len() {
        if !quoted {
            let Some(skip) = find_either(&bytes[position..], b',', b'"') else {
                break;
            };
            position += skip;
        } else if !escaped {
            // While `escaped` is set, the byte at `position` is the escaped
            // payload of a preceding `\` and must be consumed (clearing
            // `escaped`) before `find_either` scans ahead for `"` or `\`.
            let Some(skip) = find_either(&bytes[position..], b'"', b'\\') else {
                break;
            };
            position += skip;
        }
        let byte = bytes[position];
        if escaped {
            // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "false is exactly bool::default(); the assignment still executes")]
            escaped = false;
        } else if quoted && byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            quoted = !quoted;
        } else {
            let item = trim_ows(&bytes[start..position]);
            *present |= validate_present_item(item, validate_item)?;
            start = position + 1;
        }
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        position +=
        // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        1;
    }
    if
    // #[gamma::skip(logical.or_remove_right, tag = "equivalent", reason = "escaped becomes true only within a quoted string, and an escaped quote cannot close that string")]
    quoted || escaped {
        let error = DecodeError::new(name, DecodeErrorKind::UnterminatedQuote);
        return Err(match value_index {
            Some(index) => error.at_value(index),
            None => error,
        });
    }
    let item = trim_ows(&bytes[start..]);
    *present |= validate_present_item(item, validate_item)?;
    Ok(())
}

fn validate_present_item(item: &[u8], validate_item: &mut dyn FnMut(&[u8]) -> Result<(), DecodeError>) -> Result<bool, DecodeError> {
    if item.is_empty() {
        return Ok(false);
    }
    validate_item(item)?;
    Ok(true)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[test]
fn encode_fixed_base64_heap_fallback_matches_standard_encoding() {
    let input = [0x5a_u8; 25];
    let encoded = encode_fixed_base64(&input);
    assert_eq!(encoded.as_bytes(), STANDARD.encode(input).as_bytes());
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[test]
fn quoted_line_reports_presence_before_and_after_the_last_comma() {
    for bytes in [b"first,".as_slice(), b"first"] {
        let mut present = false;
        let mut observed = Vec::new();
        validate_quoted_line(
            &FieldName::SecWebSocketExtensions,
            bytes,
            Some(0),
            &mut |item| {
                observed.push(item.to_vec());
                Ok(())
            },
            &mut present,
        )
        .unwrap();
        assert!(present, "{bytes:?}");
        assert_eq!(observed, [b"first".to_vec()]);
    }
}

/// Removes optional whitespace without the bounds checks of range slicing.
#[inline]
pub(super) fn trim_ows(bytes: &[u8]) -> &[u8] {
    let mut trimmed = bytes;
    while let [b' ' | b'\t', rest @ ..] = trimmed {
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        trimmed = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = trimmed {
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        trimmed = rest;
    }
    trimmed
}

/// Validates a physical line and reports whether it contributes any members.
pub(super) fn validate_header_value_list(
    value: FieldValueRef<'_>,
    name: &'static FieldName,
    mut validate_item: fn(&[u8]) -> Result<(), DecodeError>,
) -> Result<bool, DecodeError> {
    let mut present = false;
    validate_quoted_line(name, value.as_bytes(), None, &mut validate_item, &mut present)?;
    Ok(present)
}

pub(super) struct CommaItems<'a> {
    bytes: &'a [u8],
    start: usize,
    position: usize,
    finished: bool,
}

impl<'a> CommaItems<'a> {
    pub(super) const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            start: 0,
            position: 0,
            finished: false,
        }
    }
}

impl<'a> Iterator for CommaItems<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        while !self.finished {
            let mut quoted = false;
            let mut escaped = false;
            while let Some(byte) = self.bytes.get(self.position).copied() {
                if escaped {
                    // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "false is exactly bool::default(); the assignment still executes")]
                    escaped = false;
                } else if quoted && byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    quoted = !quoted;
                } else if !quoted && byte == b',' {
                    let item = header_trim_ows(&self.bytes[self.start..self.position]);
                    // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                    self.position +=
                    // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                    1;
                    self.start = self.position;
                    if item.is_empty() {
                        continue;
                    }
                    return Some(item);
                }
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                self.position +=
                // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                1;
            }
            self.finished = true;
            let item = header_trim_ows(&self.bytes[self.start..]);
            if !item.is_empty() {
                return Some(item);
            }
        }
        None
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    #[cfg_attr(
        miri,
        ignore = "parses 1024/1025-item WebSocket lists at the list budget; smaller list validation runs under Miri"
    )]
    fn generic_list_helpers_apply_their_own_exact_budget() {
        let empty_members = format!("{}x", ",".repeat(1024));
        let lines = crate::source::FieldLines::single(&crate::FieldName::SecWebSocketProtocol, empty_members.as_bytes());
        super::validate_list(&lines, &mut |_| Ok(())).unwrap();
        super::validate_bare_list(&lines, |_| true, |_| Ok(())).unwrap();
        let many_members = vec!["a"; 1025].join(",");
        let lines = crate::source::FieldLines::single(&crate::FieldName::SecWebSocketProtocol, many_members.as_bytes());
        assert_eq!(
            super::validate_list(&lines, &mut |_| Ok(())).unwrap_err().kind(),
            crate::DecodeErrorKind::SourceLimitExceeded
        );
    }

    #[test]
    fn quoted_line_splitter_preserves_escaped_delimiters_and_presence() {
        for wire in [b"\"a\\\",b\",c".as_slice(), b"\"ax\",b", b"\"a\\\\\",b", b"a\\,b"] {
            let mut observed = Vec::new();
            let mut present = false;
            super::validate_quoted_line(
                &crate::FieldName::SecWebSocketExtensions,
                wire,
                Some(3),
                &mut |item| {
                    observed.push(item.to_vec());
                    Ok(())
                },
                &mut present,
            )
            .unwrap();
            let expected: Vec<_> = match wire {
                b"\"a\\\",b\",c" => vec![b"\"a\\\",b\"".to_vec(), b"c".to_vec()],
                b"\"ax\",b" => vec![b"\"ax\"".to_vec(), b"b".to_vec()],
                b"a\\,b" => vec![b"a\\".to_vec(), b"b".to_vec()],
                _ => vec![b"\"a\\\\\"".to_vec(), b"b".to_vec()],
            };
            assert_eq!(observed, expected);
            assert!(present);
            assert_eq!(super::CommaItems::new(wire).map(<[u8]>::to_vec).collect::<Vec<_>>(), expected);
        }

        for wire in [b"\"a\\".as_slice(), b"\"a"] {
            let error = super::validate_quoted_line(
                &crate::FieldName::SecWebSocketExtensions,
                wire,
                Some(3),
                &mut |_| Ok(()),
                &mut false,
            )
            .unwrap_err();
            assert_eq!(error.kind(), crate::DecodeErrorKind::UnterminatedQuote);
            assert_eq!(error.value_index(), Some(3));
        }
    }
    #[test]
    fn mixed_plain_quoted_validation_visits_each_member_once() {
        let lines = crate::source::FieldLines::single(&crate::FieldName::SecWebSocketExtensions, b"aa,bbb,x;p=\"y\"");
        let mut observed = Vec::new();
        super::validate_list(&lines, &mut |item| {
            observed.push(item.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(observed, [b"aa".to_vec(), b"bbb".to_vec(), b"x;p=\"y\"".to_vec()]);
        let mut present = false;
        super::validate_quoted_line(
            &crate::FieldName::SecWebSocketExtensions,
            b"a,b",
            Some(0),
            &mut |_| Ok(()),
            &mut present,
        )
        .unwrap();
        assert!(present);
    }

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::{
        CommaItems, base64_encoded_length, base64_sextet, canonical_tail_table, encode_fixed_base64, is_canonical_tail_pad1,
        is_canonical_tail_pad2, trim_ows, validate_bare_list, validate_canonical_base64, validate_header_value_list, validate_list,
        validate_present_item,
    };
    use crate::headers::{SecWebSocketExtensions, SecWebSocketProtocol};
    use crate::source::{FieldLines, FieldSource, MAX_CUSTOM_FIELD_LINES, MAX_CUSTOM_LIST_ITEMS};
    use crate::{DecodeErrorKind, DecodeMode, Field, FieldName, FieldValue, FieldValueRef, TestSink};

    struct RawSource<'a>(&'a [FieldValueRef<'a>]);

    impl FieldSource for RawSource<'_> {
        fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
            FieldLines::from_borrowed(name, self.0)
        }
    }

    fn assert_preserved<F: Field>(source: &impl FieldSource, mode: DecodeMode, expected: &[FieldValueRef<'_>]) {
        assert!(F::view_with(source, mode).unwrap().is_some());
        let owned = F::owned_with(source, mode).unwrap().unwrap();
        let mut output = TestSink::new();
        F::insert(&mut output, owned).unwrap();
        let lines = output.lines(F::name()).unwrap();
        assert_eq!(lines.repeated().collect::<Vec<_>>(), expected);
        assert_eq!(
            lines.repeated().map(FieldValueRef::is_sensitive).collect::<Vec<_>>(),
            expected.iter().map(|value| value.is_sensitive()).collect::<Vec<_>>()
        );
    }

    fn assert_rejected<F: Field>(source: &impl FieldSource, mode: DecodeMode) {
        F::view_with(source, mode).map(|_| ()).unwrap_err();
        F::owned_with(source, mode).map(|_| ()).unwrap_err();
    }

    #[test]
    #[cfg_attr(miri, ignore = "pure safe websocket list sweep is covered natively and under cargo careful")]
    fn empty_physical_lines_preserve_nonempty_logical_lists() {
        let empties: &[&[u8]] = if cfg!(miri) {
            &[b",, \t,".as_slice()]
        } else {
            &[b"".as_slice(), b" \t ", b",, \t,"]
        };
        for &empty in empties {
            let wire_sets: &[Vec<&[u8]>] = if cfg!(miri) {
                &[vec![empty, b"chat", b"superchat"], vec![empty, b"chat", empty, b"superchat", empty]]
            } else {
                &[
                    vec![empty, b"chat", b"superchat"],
                    vec![b"chat".as_slice(), empty, b"superchat"],
                    vec![b"chat".as_slice(), b"superchat", empty],
                    vec![empty, b"chat", empty, b"superchat", empty],
                ]
            };
            for wires in wire_sets {
                let values: Vec<_> = wires
                    .iter()
                    .enumerate()
                    .map(|(index, bytes)| FieldValueRef::new(bytes).with_sensitive(index % 2 == 0))
                    .collect();
                let raw = RawSource(&values);
                for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                    assert_preserved::<SecWebSocketProtocol>(&raw, mode, &values);
                    assert_preserved::<SecWebSocketExtensions>(&raw, mode, &values);
                    let protocols = SecWebSocketProtocol::view_with(&raw, mode).unwrap().unwrap();
                    assert_eq!(protocols.protocols().collect::<Result<Vec<_>, _>>().unwrap(), ["chat", "superchat"]);
                    let owned = SecWebSocketProtocol::owned_with(&raw, mode).unwrap().unwrap();
                    assert_eq!(owned.protocols().collect::<Result<Vec<_>, _>>().unwrap(), ["chat", "superchat"]);
                    let extensions = SecWebSocketExtensions::view_with(&raw, mode).unwrap().unwrap();
                    assert_eq!(
                        extensions.extensions().map(|item| item.unwrap().name()).collect::<Vec<_>>(),
                        ["chat", "superchat"]
                    );
                    let owned = SecWebSocketExtensions::owned_with(&raw, mode).unwrap().unwrap();
                    assert_eq!(
                        owned.extensions().map(|item| item.unwrap().name()).collect::<Vec<_>>(),
                        ["chat", "superchat"]
                    );

                    #[cfg(any(test, feature = "http"))]
                    {
                        let mut map = http::HeaderMap::new();
                        for name in [SecWebSocketProtocol::name(), SecWebSocketExtensions::name()] {
                            for value in &values {
                                map.append(name.as_str(), http::HeaderValue::try_from(*value).unwrap());
                            }
                        }
                        assert_preserved::<SecWebSocketProtocol>(&map, mode, &values);
                        assert_preserved::<SecWebSocketExtensions>(&map, mode, &values);
                    }
                }
            }
        }
    }

    #[test]
    fn empty_lines_do_not_hide_missing_or_malformed_members_or_source_limits() {
        let empty = FieldValueRef::new(b", \t,");
        let valid = FieldValueRef::new(b"chat");
        let too_many_items = (!cfg!(miri)).then(|| vec!["chat"; MAX_CUSTOM_LIST_ITEMS + 1].join(","));
        let mut cases = vec![
            vec![FieldValueRef::new(b""), FieldValueRef::new(b" \t"), empty],
            vec![empty, valid, FieldValueRef::new(b"not valid"), empty],
            vec![empty, valid, FieldValueRef::new(b"bad\r\n"), empty],
            vec![empty, valid, FieldValueRef::new(b"x; p=\"unterminated"), empty],
        ];
        if let Some(too_many_items) = too_many_items.as_deref() {
            cases.push(vec![empty, FieldValueRef::new(too_many_items.as_bytes()), empty]);
        }
        if !cfg!(miri) {
            let mut too_many_lines = vec![empty; MAX_CUSTOM_FIELD_LINES];
            too_many_lines.push(valid);
            cases.push(too_many_lines);
        }
        for values in cases {
            let raw = RawSource(&values);
            for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                assert_rejected::<SecWebSocketProtocol>(&raw, mode);
                assert_rejected::<SecWebSocketExtensions>(&raw, mode);
            }
        }

        #[cfg(any(test, feature = "http"))]
        for wires in [["", " \t", ",, "], ["", "chat", "not valid"], ["", "chat", "x; p=\"unterminated"]] {
            let mut map = http::HeaderMap::new();
            for name in [SecWebSocketProtocol::name(), SecWebSocketExtensions::name()] {
                for wire in wires {
                    map.append(name.as_str(), http::HeaderValue::from_str(wire).unwrap());
                }
            }
            for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
                assert_rejected::<SecWebSocketProtocol>(&map, mode);
                assert_rejected::<SecWebSocketExtensions>(&map, mode);
            }
        }
    }

    fn validate_alpha(item: &[u8]) -> Result<(), crate::DecodeError> {
        item.iter()
            .all(u8::is_ascii_alphabetic)
            .then_some(())
            .ok_or_else(|| crate::DecodeError::new(&FieldName::SecWebSocketProtocol, DecodeErrorKind::InvalidToken))
    }

    fn reject_named_item(item: &[u8]) -> Result<(), crate::DecodeError> {
        if item == b"reject" {
            Err(crate::DecodeError::new(
                &FieldName::SecWebSocketExtensions,
                DecodeErrorKind::InvalidToken,
            ))
        } else {
            Ok(())
        }
    }

    #[test]
    fn canonical_tail_table_matches_the_sextet_arithmetic() {
        let build: fn() -> [u8; 256] = canonical_tail_table;
        let runtime_table = std::hint::black_box(build)();
        for byte in 0..=u8::MAX {
            let sextet = base64_sextet(byte);
            assert_eq!(runtime_table[usize::from(byte)], super::CANONICAL_TAIL[usize::from(byte)]);
            assert_eq!(
                is_canonical_tail_pad1(byte),
                sextet.is_some_and(|value| value.trailing_zeros() >= 2),
                "one-pad classification differs for {byte:#04x}"
            );
            assert_eq!(
                is_canonical_tail_pad2(byte),
                sextet.is_some_and(|value| value.trailing_zeros() >= 4),
                "two-pad classification differs for {byte:#04x}"
            );
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "exhaustive base64 byte-substitution oracle; native and cargo-careful runs retain every substitution while compact WebSocket key/accept tests run under Miri"
    )]
    fn fixed_base64_substitutions_match_standard_decoder() {
        for decoded_length in [0, 1, 2, 3, 16, 20] {
            let encoded = STANDARD.encode(vec![0x69; decoded_length]);
            let mut bytes = encoded.into_bytes();
            for index in 0..bytes.len() {
                let original = bytes[index];
                for byte in crate::test_support::substitution_bytes(original, index, bytes.len()) {
                    bytes[index] = byte;
                    let expected = STANDARD.decode(&bytes).is_ok_and(|decoded| decoded.len() == decoded_length);
                    assert_eq!(
                        validate_canonical_base64(&bytes, decoded_length, &FieldName::SecWebSocketKey).is_ok(),
                        expected,
                        "decoded length {decoded_length}, byte {index} replaced by {byte:#04x}"
                    );
                }
                bytes[index] = original;
            }
            assert_eq!(
                validate_canonical_base64(&bytes, decoded_length, &FieldName::SecWebSocketKey),
                Ok(())
            );
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "pure safe websocket padding byte sweep is covered natively and under cargo careful"
    )]
    fn padding_comparison_matches_each_byte() {
        for length in 0..=4 {
            let mut bytes = vec![b'='; length];
            assert!(super::all_padding(&bytes));
            for index in 0..length {
                for byte in 0..=u8::MAX {
                    bytes[index] = byte;
                    assert_eq!(super::all_padding(&bytes), byte == b'=');
                }
                bytes[index] = b'=';
            }
        }
    }

    #[test]
    fn fixed_base64_encoding_and_validation_cover_all_padding_shapes() {
        assert_eq!(encode_fixed_base64(b"a").as_bytes(), b"YQ==");
        assert_eq!(encode_fixed_base64(b"ab").as_bytes(), b"YWI=");
        assert_eq!(encode_fixed_base64(b"abc").as_bytes(), b"YWJj");
        assert_eq!(base64_encoded_length(0), Some(0));
        assert_eq!(base64_encoded_length(3), Some(4));
        assert_eq!(base64_encoded_length(usize::MAX - 2), None);
        assert_eq!(base64_encoded_length(usize::MAX), None);

        assert_eq!(validate_canonical_base64(b"YWJj", 3, &FieldName::SecWebSocketKey), Ok(()));

        let first_slow = [FieldValue::from_static("alpha, beta")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketProtocol, &first_slow).expect("nonempty values");
        assert_eq!(
            validate_bare_list(&values, |item| !item.contains(&b','), |_| Ok::<_, crate::DecodeError>(()),),
            Ok(())
        );

        let later_slow = [FieldValue::from_static("alpha"), FieldValue::from_static("beta, gamma")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketProtocol, &later_slow).expect("nonempty values");
        assert_eq!(
            validate_bare_list(&values, |item| !item.contains(&b','), |_| Ok::<_, crate::DecodeError>(()),),
            Ok(())
        );
        assert_eq!(validate_canonical_base64(b"YQ==", 1, &FieldName::SecWebSocketKey), Ok(()));
        assert_eq!(validate_canonical_base64(b"YWI=", 2, &FieldName::SecWebSocketKey), Ok(()));
        for (wire, decoded) in [
            (b"YR==".as_slice(), 1),
            (b"YWJ=".as_slice(), 2),
            (b"YW!j".as_slice(), 3),
            (b"YQ=A".as_slice(), 1),
            (b"short".as_slice(), 3),
        ] {
            let _error = validate_canonical_base64(wire, decoded, &FieldName::SecWebSocketKey).expect_err("noncanonical base64 must fail");
        }
        assert_eq!(
            validate_canonical_base64(b"", usize::MAX, &FieldName::SecWebSocketKey)
                .expect_err("length arithmetic overflows")
                .kind(),
            DecodeErrorKind::InvalidNumber
        );
    }

    #[test]
    fn list_validation_switches_between_bare_and_quoted_paths() {
        assert_eq!(validate_present_item(b"", &mut validate_alpha), Ok(false));

        let stored = [FieldValue::from_static("alpha"), FieldValue::from_static("beta, gamma")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketProtocol, &stored).expect("nonempty values");
        assert_eq!(
            validate_bare_list(&values, |item| item.iter().all(u8::is_ascii_alphabetic), validate_alpha,),
            Ok(())
        );

        let invalid = [FieldValue::from_static("alpha, bad value")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketProtocol, &invalid).expect("nonempty values");
        assert_eq!(
            validate_bare_list(&values, |item| item.iter().all(u8::is_ascii_alphabetic), validate_alpha,)
                .expect_err("invalid member propagates")
                .kind(),
            DecodeErrorKind::InvalidToken
        );

        let quoted = [FieldValue::from_static("alpha, ext=\"a,b\""), FieldValue::from_static("z")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketExtensions, &quoted).expect("nonempty values");
        let mut seen = Vec::new();
        let mut collect_item = |item: &[u8]| {
            seen.push(item.to_vec());
            Ok(())
        };
        validate_list(&values, &mut collect_item).expect("quoted comma remains in one item");
        assert_eq!(seen, [b"alpha".to_vec(), b"ext=\"a,b\"".to_vec(), b"z".to_vec()]);

        let unterminated = [FieldValue::from_static("alpha"), FieldValue::from_static("\"beta")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketExtensions, &unterminated).expect("nonempty values");
        let error = validate_list(&values, &mut |_| Ok::<_, crate::DecodeError>(())).expect_err("unterminated quote");
        assert_eq!(error.kind(), DecodeErrorKind::UnterminatedQuote);
        assert_eq!(error.value_index(), Some(1));

        let quoted_then_unterminated = [FieldValue::from_static("ext=\"a,b\""), FieldValue::from_static("\"unterminated")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketExtensions, &quoted_then_unterminated).expect("nonempty values");
        let error = validate_list(&values, &mut |_| Ok::<_, crate::DecodeError>(())).expect_err("later unterminated quote");
        assert_eq!(error.kind(), DecodeErrorKind::UnterminatedQuote);
        assert_eq!(error.value_index(), Some(1));

        let quoted = [FieldValue::from_static("reject, ext=\"a,b\"")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketExtensions, &quoted).expect("nonempty values");
        assert_eq!(
            validate_list(&values, &mut reject_named_item)
                .expect_err("delimiter item error propagates")
                .kind(),
            DecodeErrorKind::InvalidToken
        );

        let quoted = [FieldValue::from_static("ext=\"a,b\", tail")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketExtensions, &quoted).expect("nonempty values");
        assert_eq!(
            validate_list(&values, &mut |_| {
                Err::<(), _>(crate::DecodeError::new(
                    &FieldName::SecWebSocketExtensions,
                    DecodeErrorKind::InvalidToken,
                ))
            })
            .expect_err("quoted delimiter item error propagates")
            .kind(),
            DecodeErrorKind::InvalidToken
        );

        let quoted = [FieldValue::from_static("ext=\"a,b\", reject")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketExtensions, &quoted).expect("nonempty values");
        assert_eq!(
            validate_list(&values, &mut reject_named_item)
                .expect_err("final item error propagates")
                .kind(),
            DecodeErrorKind::InvalidToken
        );
    }

    #[test]
    fn comma_items_header_value_lists_and_ows_handle_empty_and_quoted_members() {
        assert_eq!(trim_ows(b" \t value \t "), b"value");
        assert_eq!(
            CommaItems::new(b", alpha, ext=\"a,b\",, omega ").collect::<Vec<_>>(),
            [b"alpha".as_slice(), b"ext=\"a,b\"".as_slice(), b"omega".as_slice()]
        );

        let escaped = [FieldValue::from_static("ext=\"a\\,b\", tail")];
        let values = FieldLines::from_slice(&FieldName::SecWebSocketExtensions, &escaped).expect("nonempty values");
        let mut seen = Vec::new();
        let mut collect_item = |item: &[u8]| {
            seen.push(item.to_vec());
            Ok(())
        };
        validate_list(&values, &mut collect_item).expect("escaped comma remains quoted");
        assert_eq!(seen, [b"ext=\"a\\,b\"".to_vec(), b"tail".to_vec()]);

        let value = FieldValue::from_static("alpha, beta");
        assert_eq!(
            CommaItems::new(b"ext=\"a\\,b\", tail").collect::<Vec<_>>(),
            [b"ext=\"a\\,b\"".as_slice(), b"tail".as_slice()]
        );
        assert_eq!(
            validate_header_value_list(value.as_field_value_ref(), &FieldName::SecWebSocketProtocol, validate_alpha,),
            Ok(true)
        );
        let empty = FieldValue::from_static(",,,");
        assert_eq!(
            validate_header_value_list(empty.as_field_value_ref(), &FieldName::SecWebSocketProtocol, validate_alpha,),
            Ok(false)
        );
    }
}
