// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;
use crate::format::Dynamic;

#[test]
fn configured_numeric_fields_quote_comment_prefixes_only_at_record_start() {
    let dialect = Dialect {
        comment: Some(b'1'),
        ..Dialect::CSV
    };
    for (is_first, expected) in [(true, b"\"123\"".as_slice()), (false, b"123".as_slice())] {
        let mut output = b"prefix".to_vec();
        write_configured_field(&mut output, dialect, Quoting::NonNumeric, Nulls::None, b"123", is_first).unwrap();
        assert_eq!(&output[..6], b"prefix");
        assert_eq!(&output[6..], expected);

        let mut unquoted = b"prefix".to_vec();
        let result = write_configured_field(&mut unquoted, dialect, Quoting::Never, Nulls::None, b"123", is_first);
        if is_first {
            let error = result.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Encode);
            assert_eq!(error.to_string(), "field requires quoting");
            assert_eq!(unquoted, b"prefix");
        } else {
            result.unwrap();
            assert_eq!(unquoted, b"prefix123");
        }
    }
}

#[test]
fn csv_record_slices_distinguish_zero_single_empty_and_single_nonempty_fields() {
    for (fields, encoded) in [
        (vec![], b"\n".as_slice()),
        (vec![b"".as_slice()], b"\"\"\n".as_slice()),
        (vec![b"value".as_slice()], b"value\n".as_slice()),
        (vec![b"a,b".as_slice()], b"\"a,b\"\n".as_slice()),
        (vec![b"".as_slice(), b"".as_slice()], b",\n".as_slice()),
    ] {
        let mut output = b"previous\n".to_vec();
        write_csv_record_slices(&mut output, &fields).expect("test CSV record fits in output buffer");
        assert_eq!(&output[..9], b"previous\n");
        assert_eq!(&output[9..], encoded);
    }
}

#[derive(Default)]
struct ScalarSink(Vec<u8>);

impl ByteSink for ScalarSink {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn reserve(&mut self, _additional: usize) {}

    fn push(&mut self, byte: u8) {
        assert!(self.0.len() < 1024, "field writer must make progress");
        self.0.push(byte);
    }

    fn extend(&mut self, bytes: &[u8]) {
        assert!(self.0.len() + bytes.len() < 1024, "field writer must make progress");
        self.0.extend_from_slice(bytes);
    }

    fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }
}

#[derive(Default)]
struct ReservingSink {
    bytes: Vec<u8>,
    requests: Vec<usize>,
}

impl ByteSink for ReservingSink {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn reserve(&mut self, additional: usize) {
        self.requests.push(additional);
        self.bytes.reserve(additional);
    }

    fn push(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    fn extend(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn truncate(&mut self, len: usize) {
        self.bytes.truncate(len);
    }
}

#[test]
fn runtime_csv_emission_reserves_the_first_record_hint_only_for_an_empty_sink() {
    for count in [1, 2, 4, 5, 6] {
        for prefix in [b"".as_slice(), b"previous\n"] {
            let mut sink = ReservingSink {
                bytes: prefix.to_vec(),
                requests: Vec::new(),
            };
            let fields = vec![b"v".as_slice(); count];
            assert_eq!(
                emit_record_runtime(&mut sink, Dialect::CSV, Quoting::Necessary, fields).unwrap(),
                count
            );
            let mut expected = prefix.to_vec();
            for index in 0..count {
                expected.push(b'v');
                expected.push(if index + 1 == count { b'\n' } else { b',' });
            }
            assert_eq!(sink.bytes, expected);
            if prefix.is_empty() && count > 1 {
                assert_eq!(sink.requests.len(), 1);
                assert!(sink.requests[0] >= expected.len());
            } else {
                assert!(sink.requests.is_empty());
            }
        }
    }
}

#[test]
fn numeric_comment_prefixes_are_protected_only_in_the_first_record_field() {
    let dialect = Dialect {
        comment: Some(b'1'),
        ..Dialect::CSV
    };
    for quoting in [Quoting::Necessary, Quoting::NonNumeric] {
        for nulls in [Nulls::None, Nulls::Mysql, Nulls::PostgresCsv] {
            let mut output = ScalarSink(b"previous\n".to_vec());
            let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut output, DirectEncodeFormat::new(dialect, quoting, nulls));
            visitor.write_field(b"123").unwrap();
            visitor.write_field(b"123").unwrap();
            assert_eq!(visitor.finish(), 2);
            assert_eq!(output.0, b"previous\n\"123\",123\n");
        }
        let mut output = ScalarSink(b"previous\n".to_vec());
        assert_eq!(emit_record_runtime(&mut output, dialect, quoting, [b"123", b"123"]).unwrap(), 2);
        assert_eq!(output.0, b"previous\n\"123\",123\n");
    }
}

#[test]
fn escaped_field_prefix_protection_does_not_leak_into_later_fields() {
    let dialect = Dialect {
        comment: Some(b'#'),
        escape: Escape::Unquoted(b'!'),
        ..Dialect::CSV
    };
    for field in [b"#value".as_slice(), b"\xef\xbb\xbfvalue"] {
        for first in [false, true] {
            let mut output = ScalarSink(b"prefix".to_vec());
            write_unquoted_escaped_field(&mut output, dialect, b'!', field, first);
            let mut expected = b"prefix".to_vec();
            if first {
                expected.push(b'!');
            }
            expected.extend_from_slice(field);
            assert_eq!(output.0, expected);
        }
    }
}

#[cfg(any(test, feature = "benchmarking"))]
#[test]
fn benchmark_field_kernels_exclude_document_prefix_rules_and_reuse_allocations() {
    let field = b"\xef\xbb\xbfvalue";
    assert!(!benchmark_needs_csv_quotes(field));
    let mut output = Vec::new();
    benchmark_unquoted_escape(&mut output, field);
    assert_eq!(output, field);
    for len in [0, 1, 31, 32, 33] {
        let field = vec![b'"'; len];
        for repetitions in [0, 1, 3] {
            assert_eq!(benchmark_escape_double_quote(&field, repetitions), (2 * len + 2) * repetitions);
        }
    }
}

#[test]
fn direct_empty_and_null_fields_preserve_their_distinction_under_every_quoting_policy() {
    for dialect in [
        Dialect::CSV,
        Dialect {
            delimiter: b';',
            quote: b'\'',
            ..Dialect::CSV
        },
    ] {
        for quoting in [
            Quoting::Necessary,
            Quoting::NonNumeric,
            Quoting::Always,
            Quoting::Never,
            Quoting::Raw,
        ] {
            for nulls in [Nulls::None, Nulls::PostgresCsv, Nulls::Mysql] {
                for explicit_null in [false, true] {
                    for count in 0..=3 {
                        let mut output = ScalarSink(b"previous\n".to_vec());
                        let mut visitor =
                            DirectEncodeVisitor::<Dynamic, _>::new(&mut output, DirectEncodeFormat::new(dialect, quoting, nulls));
                        for _ in 0..count {
                            if explicit_null {
                                visitor.write_null_field();
                            } else {
                                visitor.write_field(b"").unwrap();
                            }
                        }
                        assert_eq!(visitor.finish(), count);
                        let empty_quoted = [dialect.quote, dialect.quote];
                        let field_bytes: &[u8] = match (explicit_null, nulls) {
                            (true, Nulls::Mysql) => b"\\N",
                            (true, Nulls::PostgresCsv) => b"",
                            // PostgreSQL CSV distinguishes non-NULL empty from unquoted NULL by quoting `""`.
                            (false, Nulls::PostgresCsv) => &empty_quoted,
                            (true | false, Nulls::None) | (false, Nulls::Mysql) => match quoting {
                                Quoting::Always | Quoting::NonNumeric => &empty_quoted,
                                // A lone empty field must be quoted under `Necessary` so it is not read as a blank record.
                                Quoting::Necessary if count == 1 => &empty_quoted,
                                Quoting::Necessary | Quoting::Never | Quoting::Raw => b"",
                            },
                        };
                        let mut expected = b"previous\n".to_vec();
                        for index in 0..count {
                            if index != 0 {
                                expected.push(dialect.delimiter);
                            }
                            expected.extend_from_slice(field_bytes);
                        }
                        expected.push(b'\n');
                        assert_eq!(
                            output.0, expected,
                            "{dialect:?} {quoting:?} {nulls:?} null={explicit_null} count={count}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn direct_field_visitors_apply_bom_and_comment_protection_to_record_first_fields_only() {
    for dialect in [
        Dialect::CSV,
        Dialect {
            delimiter: b';',
            quote: b'\'',
            comment: Some(b'#'),
            ..Dialect::CSV
        },
    ] {
        for (quoting, always_quoted) in [(Quoting::Necessary, false), (Quoting::NonNumeric, true)] {
            for field in [b"\xEF\xBB\xBFx".as_slice(), b"#x"] {
                for first in [false, true] {
                    let mut output = ScalarSink(b"previous\n".to_vec());
                    let mut visitor =
                        DirectEncodeVisitor::<Dynamic, _>::new(&mut output, DirectEncodeFormat::new(dialect, quoting, Nulls::None));
                    let mut expected = b"previous\n".to_vec();
                    if !first {
                        visitor.write_field(b"safe").unwrap();
                        if always_quoted {
                            expected.push(dialect.quote);
                        }
                        expected.extend_from_slice(b"safe");
                        if always_quoted {
                            expected.push(dialect.quote);
                        }
                        expected.push(dialect.delimiter);
                    }
                    visitor.write_field(field).unwrap();
                    let starts_with_bom = field.starts_with(b"\xEF\xBB\xBF");
                    let starts_with_comment = dialect.comment == Some(field[0]);
                    let quoted = always_quoted || (first && (starts_with_bom || starts_with_comment));
                    if quoted {
                        expected.push(dialect.quote);
                    }
                    expected.extend_from_slice(field);
                    if quoted {
                        expected.push(dialect.quote);
                    }
                    expected.push(b'\n');
                    assert_eq!(visitor.finish(), if first { 1 } else { 2 });
                    assert_eq!(output.0, expected);
                }
            }
        }
    }
}

#[test]
fn scalar_visitors_keep_numbers_and_booleans_unquoted_in_unquoted_escape_formats() {
    for dialect in [
        Dialect::CSV,
        Dialect {
            escape: Escape::Mysql,
            ..Dialect::CSV
        },
        #[cfg(any(test, feature = "multibyte"))]
        FormatOptions::CSV.delimiter_sequence(b"||").dialect,
        #[cfg(any(test, feature = "multibyte"))]
        FormatOptions::CSV.delimiter_sequence(b"||").escape(Escape::Mysql).dialect,
    ] {
        for (quoting, quote_bool, quote_number) in [
            (Quoting::Necessary, false, false),
            (Quoting::NonNumeric, true, false),
            (Quoting::Always, true, true),
            (Quoting::Never, false, false),
            (Quoting::Raw, false, false),
        ] {
            let mut output = ScalarSink(b"previous\n".to_vec());
            let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut output, DirectEncodeFormat::new(dialect, quoting, Nulls::None));
            let mut expected = b"previous\n".to_vec();
            let mut number = ryu::Buffer::new();
            for (index, (scalar, quoted)) in [
                (RenderedScalar::boolean(true), quote_bool),
                (RenderedScalar::float(&mut number, -1.5_f64), quote_number),
                (RenderedScalar::boolean(false), quote_bool),
            ]
            .into_iter()
            .enumerate()
            {
                if index != 0 {
                    expected.extend_from_slice(if dialect.delimiter == b'|' { b"||" } else { b"," });
                }
                let quoted = quoted && dialect.escape != Escape::Mysql;
                if quoted {
                    expected.push(b'"');
                }
                expected.extend_from_slice(scalar.as_bytes());
                if quoted {
                    expected.push(b'"');
                }
                visitor.write_scalar_field(scalar).unwrap();
            }
            expected.push(b'\n');
            assert_eq!(visitor.finish(), 3);
            assert_eq!(output.0, expected, "{dialect:?} {quoting:?}");
        }
    }
}

#[test]
fn default_sink_methods_preserve_prefixes_quotes_and_escape_order() {
    let mut sink = ScalarSink::default();
    sink.extend_no_newlines(b"ab");
    sink.extend_prefixed_no_newlines(b'|', b"cd");
    assert_eq!(sink.0, b"ab|cd");
    for (field, first, expected) in [
        (b"plain".as_slice(), false, b"plain".as_slice()),
        (b"a,b", false, b"\"a,b\""),
        (b"a\"b", false, b"\"a\"\"b\""),
        (b"\xEF\xBB\xBFx", true, b"\"\xEF\xBB\xBFx\""),
        (b"\xEF\xBB\xBFx", false, b"\xEF\xBB\xBFx"),
    ] {
        let mut sink = ScalarSink::default();
        sink.write_csv_necessary(field, first);
        assert_eq!(sink.0, expected);
    }
    for (field, expected) in [
        (b"plain".as_slice(), b"|plain".as_slice()),
        (b"a,b", b"|\"a,b\""),
        (b"a\"b", b"|\"a\"\"b\""),
        (b"\xEF\xBB\xBFx", b"|\xEF\xBB\xBFx"),
    ] {
        let mut sink = ScalarSink::default();
        sink.write_csv_necessary_prefixed(b'|', field);
        assert_eq!(sink.0, expected);
    }
    for field in [b"".as_slice(), b"ab", b"'ab'", b"a!b'c", b"!!''"] {
        let mut expected = vec![b'\''];
        for &byte in field {
            if byte == b'!' || byte == b'\'' {
                expected.push(b'!');
            }
            expected.push(byte);
        }
        expected.push(b'\'');
        let mut sink = ScalarSink::default();
        sink.write_quoted_escape(b'\'', b'!', field);
        assert_eq!(sink.0, expected);
    }
}

#[test]
fn scalar_and_vector_sinks_agree_for_nonstandard_unquoted_dialects() {
    for ending in [RecordEnding::Newline, RecordEnding::Byte(b'|')] {
        for escape_cr in [false, true] {
            for mysql in [false, true] {
                let dialect = Dialect {
                    delimiter: b';',
                    quote: b'\'',
                    record_ending: ending,
                    ..Dialect::CSV
                };
                let field = b";',\n\r\t\0\x08\x1a!|";
                let mut scalar = ScalarSink::default();
                let mut vector = Vec::new();
                scalar.write_unquoted_escaped(dialect, b'!', field, escape_cr, mysql);
                ByteSink::write_unquoted_escaped(&mut vector, dialect, b'!', field, escape_cr, mysql);
                assert_eq!(vector, scalar.0);
                if !mysql && !escape_cr && ending == RecordEnding::Byte(b'|') {
                    assert_eq!(vector, b"!;!',\n\r\t\0\x08\x1a!!!|");
                }
            }
        }
    }
}

#[test]
fn field_writers_protect_only_the_first_field_from_bom_and_comment_prefixes() {
    for dialect in [
        Dialect::CSV,
        Dialect {
            delimiter: b';',
            comment: Some(b'#'),
            ..Dialect::CSV
        },
    ] {
        for quoting in [Quoting::Necessary, Quoting::NonNumeric, Quoting::Never] {
            for field in [b"\xEF\xBB\xBF123".as_slice(), b"#123"] {
                if field[0] == b'#' && dialect.comment.is_none() {
                    continue;
                }
                for first in [false, true] {
                    let mut output = ScalarSink::default();
                    let result = write_record_field(&mut output, dialect, quoting, field, first);
                    if quoting == Quoting::Never && first {
                        assert_eq!(result.expect_err("cannot protect prefix").kind(), ErrorKind::Encode);
                    } else {
                        result.expect("encodable");
                        let quoted = first || quoting == Quoting::NonNumeric;
                        let mut expected = Vec::new();
                        if quoted {
                            expected.push(b'"');
                        }
                        expected.extend_from_slice(field);
                        if quoted {
                            expected.push(b'"');
                        }
                        assert_eq!(output.0, expected);
                    }
                }
            }
        }
    }
}

#[test]
fn byte_record_endings_do_not_treat_carriage_returns_as_newlines() {
    let dialect = Dialect {
        record_ending: RecordEnding::Byte(b'|'),
        ..Dialect::CSV
    };
    for field in [b"\r".as_slice(), b"a\rb", b"\n"] {
        assert!(!needs_quotes(dialect, field, false));
        assert!(!needs_quotes_blocks(b',', b'"', b'|', false, field));
        assert!(!needs_quotes_words(b',', b'"', b'|', false, field));
    }
    assert!(!needs_csv_quotes(b"\xEF\xBB\xBFx", false));
}

#[test]
#[cfg(any(test, feature = "index"))]
fn counted_sink_tracks_newline_prefixes_and_truncates_at_the_exact_boundary() {
    let mut bytes = b"old\n".to_vec();
    let mut sink = CountedSink {
        buffer: &mut bytes,
        newlines: 1,
    };
    sink.reserve(2048);
    assert!(sink.buffer.capacity() >= 2052);
    sink.extend_prefixed_no_newlines(b'\n', b"data");
    assert_eq!(sink.newlines, 2);
    sink.extend_prefixed_no_newlines(b'|', b"tail");
    assert_eq!(sink.newlines, 2);
    sink.truncate(4);
    assert_eq!(sink.newlines, 1);
    assert_eq!(sink.buffer, b"old\n");
    sink.truncate(3);
    assert_eq!(sink.newlines, 0);
    assert_eq!(sink.buffer, b"old");
}

#[test]
fn vector_sink_reservation_prevents_reallocation_during_the_promised_append() {
    let mut output = vec![b'x'];
    ByteSink::reserve(&mut output, 2048);
    assert!(output.capacity() >= 2049);
    let allocation = output.as_ptr();
    ByteSink::extend_no_newlines(&mut output, &[b'y'; 2048]);
    assert_eq!(output.as_ptr(), allocation);
    assert_eq!(output.len(), 2049);
}
