// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for Python's `QUOTE_NONE`-plus-`escapechar` dialect.
//!
//! The corpus below is not hand-written: it is the exact output of Python's
//! `csv.writer(quoting=csv.QUOTE_NONE, escapechar='\\', lineterminator='\n')`
//! over the records in [`RECORDS`], and Python reads it back as those same
//! records. Both directions are checked against it, so "Python-compatible"
//! means byte equality with Python rather than agreement with our own reading
//! of the specification.

use std::error::Error as StdError;

use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, Escape, FormatOptions, Headers, Limits, ParseOptions, Quoting, RecordEnding};
use coseva::stream::adapters::{BytesWriter, SliceReader};
use coseva::{Error, ErrorKind};

/// The records the corpus encodes, in order.
///
/// Every one exercises something the dialect has to escape rather than quote:
/// a delimiter, a record terminator, a quote, the escape byte itself, a
/// doubled escape, an empty field, and a field ending in a space that quoting
/// would otherwise protect.
const RECORDS: &[&[&str]] = &[
    &["plain", "row", "here"],
    &["with,comma", "with\nnewline", "with\"quote"],
    &["back\\slash", "tab\there", "trailing "],
    &["", "empty first", ""],
    &["\\", "\\\\", "a\\,b"],
    &["#hash", "N", "\\N"],
];

/// Byte-for-byte what Python's writer produces from [`RECORDS`].
const PYTHON_OUTPUT: &[u8] = b"plain,row,here\n\
with\\,comma,with\\\nnewline,with\\\"quote\n\
back\\\\slash,tab\there,trailing \n\
,empty first,\n\
\\\\,\\\\\\\\,a\\\\\\,b\n\
#hash,N,\\\\N\n";

/// Read `input` as the Python dialect, with no header record.
fn read(input: &[u8], format: FormatOptions) -> Result<Vec<Vec<String>>, Error> {
    let mut parser = SliceReader::with_options(input, format, ParseOptions::new().headers(Headers::None))?;
    let mut records = Vec::new();
    while let Some(mut line) = parser.next_line()? {
        records.push(
            line.record()?
                .iter()
                .map(|field| String::from_utf8_lossy(field).into_owned())
                .collect(),
        );
    }
    Ok(records)
}

/// Write `records` as the Python dialect, with no header record.
fn write(records: &[&[&str]], format: FormatOptions) -> Result<Vec<u8>, Error> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(format, EmitOptions::new().headers(coseva::config::WriteHeaders::None), &memory)?;
    for record in records {
        writer.push(record.iter().map(|field| field.as_bytes()))?;
    }
    writer.finish_vec()
}

#[test]
fn python_output_reads_back_as_the_records_python_wrote() -> Result<(), Box<dyn StdError>> {
    let expected: Vec<Vec<String>> = RECORDS
        .iter()
        .map(|record| record.iter().map(|f| (*f).to_owned()).collect())
        .collect();

    assert_eq!(read(PYTHON_OUTPUT, FormatOptions::PYTHON_ESCAPED)?, expected);
    Ok(())
}

#[test]
fn writing_produces_exactly_what_python_produces() -> Result<(), Box<dyn StdError>> {
    assert_eq!(write(RECORDS, FormatOptions::PYTHON_ESCAPED)?, PYTHON_OUTPUT);
    Ok(())
}

/// In Python's `QUOTE_NONE` mode, quotes have no special meaning on read:
/// bare quotes and backslash-escaped quotes both decode as literal `"` bytes,
/// and emitted output round-trips back to the original records.
#[test]
fn python_escaped_treats_bare_and_escaped_quotes_as_literal_bytes() -> Result<(), Box<dyn StdError>> {
    let bare = read(b"\"quoted\",a\"b,plain\n", FormatOptions::PYTHON_ESCAPED)?;
    assert_eq!(bare, vec![vec!["\"quoted\"", "a\"b", "plain"]]);

    let emitted = write(RECORDS, FormatOptions::PYTHON_ESCAPED)?;
    let expected: Vec<Vec<String>> = RECORDS
        .iter()
        .map(|record| record.iter().map(|f| (*f).to_owned()).collect())
        .collect();
    assert_eq!(read(&emitted, FormatOptions::PYTHON_ESCAPED)?, expected);
    Ok(())
}

/// The escape byte is configurable, which is the whole difference from
/// `Escape::Mysql` besides the alphabet.
#[test]
fn the_escape_byte_is_not_fixed_to_a_backslash() -> Result<(), Box<dyn StdError>> {
    let format = FormatOptions::CSV.escape(Escape::Unquoted(b'!')).quoting(Quoting::Never);
    let records = read(b"a!,b,c\n!!,d\n", format)?;

    assert_eq!(records, vec![vec!["a,b", "c"], vec!["!", "d"]]);
    Ok(())
}

/// `Escape::Mysql` decodes its escaped byte through an alphabet and this does
/// not. Reading the same bytes both ways is the clearest statement of that.
#[test]
fn an_escaped_byte_is_literal_rather_than_an_alphabet_lookup() -> Result<(), Box<dyn StdError>> {
    let input = b"a\\nb,c\\tz\n";

    let python = read(input, FormatOptions::PYTHON_ESCAPED)?;
    assert_eq!(python, vec![vec!["anb", "ctz"]]);

    let mysql = read(input, FormatOptions::CSV.escape(Escape::Mysql).quoting(Quoting::Never))?;
    assert_eq!(mysql, vec![vec!["a\nb", "c\tz"]]);
    Ok(())
}

/// A record with no escape byte in it takes the vectorized path, and one with
/// an escape byte falls back. Both must produce the same fields, which is what
/// makes the fallback invisible.
#[test]
fn escaped_and_unescaped_records_agree_in_one_document() -> Result<(), Box<dyn StdError>> {
    let records = read(b"a,b,c\nd\\,e,f,g\nh,i,j\n", FormatOptions::PYTHON_ESCAPED)?;

    assert_eq!(records, vec![vec!["a", "b", "c"], vec!["d,e", "f", "g"], vec!["h", "i", "j"],]);
    Ok(())
}

/// A trailing escape at EOF with no following byte is retained literally.
/// This is Coseva-specific behavior for incomplete unquoted-escape records.
#[test]
fn a_trailing_escape_is_taken_literally() -> Result<(), Box<dyn StdError>> {
    assert_eq!(read(b"a,b\\", FormatOptions::PYTHON_ESCAPED)?, vec![vec!["a", "b\\"]]);
    Ok(())
}

/// Python's writer escapes a field's trailing `\r` as `\` `\r`, and its reader
/// keeps that `\r` even though a `\n` follows. Only an unescaped `\r` belongs
/// to the line ending.
#[test]
fn an_escaped_carriage_return_before_a_newline_is_field_content() -> Result<(), Box<dyn StdError>> {
    assert_eq!(
        read(b"a\\\r\nb\\\\\r\n", FormatOptions::PYTHON_ESCAPED)?,
        vec![vec!["a\r"], vec!["b\\"]]
    );
    Ok(())
}

/// Python's writer escapes every `\r`, so a field that ends in one survives
/// the trip in the last column, and a `CrLf` document stays readable.
#[test]
fn a_carriage_return_in_a_field_is_escaped_and_round_trips() -> Result<(), Box<dyn StdError>> {
    let records: &[&[&str]] = &[&["a\r", "b\rc"], &["\r", "d\r"]];
    let encoded = write(records, FormatOptions::PYTHON_ESCAPED)?;
    assert_eq!(encoded, b"a\\\r,b\\\rc\n\\\r,d\\\r\n");
    let crlf = FormatOptions::PYTHON_ESCAPED.record_ending(RecordEnding::CrLf);
    for format in [FormatOptions::PYTHON_ESCAPED, crlf] {
        let decoded = read(&write(records, format)?, format)?;
        assert_eq!(decoded, records.iter().map(|record| record.to_vec()).collect::<Vec<_>>());
    }
    Ok(())
}

/// The escaped `\r` is field content, so it counts toward the field limit
/// like any other byte rather than being excused as half of a line ending.
#[test]
fn an_escaped_carriage_return_counts_toward_the_field_limit() {
    let mut parser = SliceReader::with_options(
        b"ab\\\r\n",
        FormatOptions::PYTHON_ESCAPED,
        ParseOptions::new().headers(Headers::None).limits(Limits::new(1000, 3, 100)),
    )
    .expect("valid options");
    let mut line = parser.next_line().expect("framed").expect("record");
    let error = line.record().expect_err("the field is four raw bytes");
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 3 });
    assert_eq!(error.location().byte, 4);
    assert_eq!(error.location().field, 0);
}

/// An escape byte colliding with a structural byte cannot be honored, so it
/// is rejected at construction rather than parsed ambiguously.
#[test]
fn an_escape_that_collides_with_structure_is_rejected() {
    for escape in *b",\"\n" {
        let format = FormatOptions::CSV.escape(Escape::Unquoted(escape)).quoting(Quoting::Never);
        assert!(
            SliceReader::with_options(b"a,b\n", format, ParseOptions::new()).is_err(),
            "escape {escape:?} collides with a structural byte and must be rejected",
        );
    }
}
