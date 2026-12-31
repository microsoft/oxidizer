// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Errors: what went wrong, and exactly where.
//!
//! Every error carries a [`Location`] — byte offset, line, record, and field —
//! because "invalid CSV" is not an actionable bug report for a 4 GB file. This
//! example walks the error kinds you are most likely to hit, shows how to
//! report them, and shows how to accept input that a strict parser rejects.
//!
//! Run with: `cargo run --example errors`

mod common;

use common::{AppError, ResultExt as _};
use coseva::ErrorKind;
use coseva::config::{FormatOptions, Headers, ParseOptions, Recovery, Syntax};
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

fn main() -> Result<(), AppError> {
    locating().context("running error location example")?;
    kinds().context("running error kinds example")?;
    fatal().context("running fatal syntax error example")?;
    recovery().context("running permissive recovery example")?;
    Ok(())
}

/// Reporting an error usefully.
fn locating() -> Result<(), coseva::Error> {
    println!("== locating an error ==");

    // A syntax error is raised by the parser, so it carries the full
    // location: byte offset, line, record, and field.
    let input = "city,population\nBoston,650706\nBris\"tol,467099\n";
    let mut parser = SliceReader::<Csv>::new(input.as_bytes(), ParseOptions::new())?;
    let mut failure = None;
    while failure.is_none() {
        match parser.next_line() {
            Ok(Some(mut line)) => failure = line.record().err(),
            Ok(None) => break,
            Err(error) => failure = Some(error),
        }
    }
    let error = failure.expect("locating fixture has a stray quote in the third record");
    let location = error.location();
    println!(
        "  byte {}, line {}, record {}, field {:?}: {:?}",
        location.byte,
        location.line,
        location.record,
        location.field,
        error.kind()
    );

    // A conversion error raised by `Record::parse` knows only the field index
    // it was given; the surrounding position is not available to it. Decoding
    // through the parser (`Line::decoded`, `decoded_records`) routes the same
    // error back out through the parser, which fills the rest in.
    let mut parser = SliceReader::<Csv>::new("city,population\nBristol,not-a-number\n".as_bytes(), ParseOptions::new())?;
    let mut line = parser
        .next_line()?
        .expect("conversion fixture has one data row after the header row");
    let record = line.record()?;
    let error = record.parse::<u64>(1).expect_err("not a number");
    println!("  field-only location: field {:?}: {:?}", error.location().field, error.kind());
    println!();
    Ok(())
}

/// Matching on the kind, when the response depends on the failure.
fn kinds() -> Result<(), coseva::Error> {
    println!("== error kinds ==");

    let cases: [(&str, &[u8]); 3] = [
        ("stray quote in an unquoted field", b"a,b\"c\n"),
        ("text after a closing quote", b"\"a\"x,b\n"),
        ("unterminated quoted field", b"\"a,b\n"),
    ];

    for (label, input) in cases {
        let mut parser = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
        let outcome = parser.next_line().and_then(|line| {
            assert!(
                line.is_some(),
                "error-kind case `{label}` fixture has one nonempty data row with headers disabled",
            );
            line.expect("asserted Some above for the one-row error-kind fixture")
                .record()
                .map(|record| record.len())
        });
        match outcome {
            Ok(count) => println!("  {label:>34}: accepted, {count} fields"),
            Err(error) => match error.kind() {
                ErrorKind::UnexpectedQuote => println!("  {label:>34}: UnexpectedQuote"),
                ErrorKind::UnexpectedByteAfterQuote(byte) => {
                    println!("  {label:>34}: UnexpectedByteAfterQuote({:?})", byte as char);
                }
                ErrorKind::UnterminatedQuotedField => println!("  {label:>34}: UnterminatedQuotedField"),
                other => println!("  {label:>34}: {other:?}"),
            },
        }
    }
    println!();
    Ok(())
}

/// A syntax error is not something to retry past.
fn fatal() -> Result<(), coseva::Error> {
    println!("== syntax errors are terminal ==");
    let mut parser = SliceReader::with_options(
        b"good,record\nbad\"record\nanother,record\n",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None),
    )?;

    parser
        .next_line()?
        .expect("fatal-error fixture has a valid first data row with headers disabled")
        .record()?;
    let first = parser
        .next_line()
        .and_then(|line| {
            line.expect("fatal-error fixture has a malformed second data row with headers disabled")
                .record()
                .map(|_| ())
        })
        .expect_err("the second record is malformed");
    println!("  first failure:  {:?}", first.kind());

    // Once the byte stream stops making sense, later offsets are guesses.
    // The parser stays failed rather than resynchronizing on a delimiter that
    // may be inside a field.
    let again = parser.next_line().err();
    println!("  parser stays failed: {}", again.is_some());
    println!();
    Ok(())
}

/// Accepting input that strict parsing rejects.
fn recovery() -> Result<(), coseva::Error> {
    println!("== permissive recovery ==");
    let input: &[u8] = b"a,b\"c,d\n\"e\" ,f\n";

    // `Recovery::PERMISSIVE` turns the common real-world mistakes into
    // accepted input instead of errors.
    let format = FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE));
    let mut parser = SliceReader::with_options(input, format, ParseOptions::new().headers(Headers::None))?;
    while let Some(mut line) = parser.next_line()? {
        let record = line.record()?;
        let fields: Vec<String> = record.iter().map(|field| String::from_utf8_lossy(field).into_owned()).collect();
        println!("  {fields:?}");
    }

    // Each relaxation is separately selectable, so you can accept exactly the
    // deviation your source produces and keep everything else strict.
    let recovery = Recovery::NONE.union(Recovery::QUOTING).union(Recovery::UNQUOTED_QUOTES);
    let format = FormatOptions::CSV.syntax(Syntax::Compatible(recovery));
    let mut parser = SliceReader::with_options(b"a,b\"c\n", format, ParseOptions::new().headers(Headers::None))?;
    let mut line = parser
        .next_line()?
        .expect("targeted-relaxation fixture has one data row with headers disabled");
    println!("  targeted relaxation: {:?}", line.record()?.get_str(1)?);
    println!();
    Ok(())
}
