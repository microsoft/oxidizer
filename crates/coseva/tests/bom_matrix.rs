// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exhaustive byte-order-mark handling matrix across every front end, scanning
//! path, read policy, and buffer/chunk size.
//!
//! `ReadBom::Reject` must report [`ErrorKind::RejectedBom`] consistently from
//! `SliceReader`, `IoReader`, and `ByteReader`. The eager general path must
//! report a leading mark before downstream syntax errors, including when a
//! one-byte buffer splits the mark across three refills.
//!
//! For every case the three front ends must produce the *same* [`Outcome`]:
//! `Detect` strips the mark and parses cleanly, `Preserve` keeps it as leading
//! field bytes, and `Reject` refuses it identically. The `SliceReader` result
//! with a full buffer is the oracle every streaming configuration must match.

use std::io::Cursor;

mod common;

use coseva::config::{BlankRecords, FormatOptions, Headers, Limits, ParseOptions, ReadBom, Recovery, Syntax, Whitespace};
use coseva::stream::ByteReader;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::{ByteRecord, Error, ErrorKind, Predicate, TextRecord};

const BOM: &[u8] = b"\xEF\xBB\xBF";

#[test]
fn split_mark_does_not_count_against_direct_read_limits() -> Result<(), Error> {
    let options = headerless().limits(Limits::new(2, 1, 1));
    let input = b"\xEF\xBB\xBFx\n";
    let mut slice = SliceReader::with_options(input, FormatOptions::CSV, options.clone())?;
    assert_eq!(slice.next_line()?.expect("record").record()?.get(0), Some(&b"x"[..]));
    let mut io = IoReader::with_options(&input[..], FormatOptions::CSV, options.clone().buffer_capacity(1))?;
    let mut bytes = ByteRecord::new();
    assert!(io.read_byte_record_into(&mut bytes)?);
    for text in [false, true] {
        let mut push = ByteReader::with_options(FormatOptions::CSV, options.clone())?;
        let mut strings = TextRecord::new();
        let mut output = ByteRecord::new();
        for (index, byte) in input.chunks(1).enumerate() {
            let mut items = push.push(byte)?;
            let found = if text {
                items.read_text_record_into(&mut strings)?
            } else {
                items.read_byte_record_into(&mut output)?
            };
            assert_eq!(found, index == input.len() - 1);
        }
        if text {
            assert_eq!(strings.get(0), Some("x"));
            assert_eq!(strings.byte_range(), bytes.byte_range());
        } else {
            assert_eq!(output, bytes);
            assert_eq!(output.byte_range(), bytes.byte_range());
        }
    }
    Ok(())
}

#[test]
fn split_text_record_errors_keep_absolute_locations_and_stop_all_frontends() -> Result<(), Error> {
    let input = b"good\nbad,\xff\nnext\n";
    let mut output = TextRecord::new();
    let mut slice = SliceReader::with_options(input, FormatOptions::CSV, headerless())?;
    assert!(slice.next_line()?.is_some());
    let expected = slice
        .next_line()?
        .expect("second record")
        .read_text_record_into(&mut output)
        .expect_err("invalid UTF-8");
    assert_eq!(slice.next_line().expect_err("failed parser").kind(), expected.kind());

    let mut io = IoReader::with_options(&input[..], FormatOptions::CSV, headerless().buffer_capacity(2))?;
    assert!(io.read_text_record_into(&mut output)?);
    let error = io.read_text_record_into(&mut output).expect_err("invalid UTF-8");
    assert_eq!(error.kind(), expected.kind());
    assert_eq!(error.location(), expected.location());
    assert_eq!(
        io.read_text_record_into(&mut output).expect_err("failed parser").kind(),
        ErrorKind::ParserFailed
    );

    let mut push = ByteReader::with_options(FormatOptions::CSV, headerless())?;
    {
        let mut items = push.push(b"good\n")?;
        assert!(items.read_text_record_into(&mut output)?);
        assert!(!items.read_text_record_into(&mut output)?);
    }
    {
        let mut items = push.push(b"bad,")?;
        assert!(!items.read_text_record_into(&mut output)?);
    }
    let error = {
        let mut items = push.push(b"\xff\n")?;
        items.read_text_record_into(&mut output).expect_err("invalid UTF-8")
    };
    assert_eq!(error.kind(), expected.kind());
    assert_eq!(error.location(), expected.location());
    assert_eq!(push.push(b"next\n").expect_err("failed parser").kind(), ErrorKind::ParserFailed);
    Ok(())
}

#[test]
fn filtered_chunk_errors_keep_absolute_locations() -> Result<(), Error> {
    let first = b"good,row\n";
    let second = b"bad\"quote,match\n";
    let document = [first.as_slice(), second.as_slice()].concat();
    let predicate = Predicate::equals(1, "match");
    let mut slice = SliceReader::with_options(&document, FormatOptions::CSV, headerless())?;
    let mut io = IoReader::with_options(document.as_slice(), FormatOptions::CSV, headerless().buffer_capacity(2))?;
    let expected = slice.next_matching_line(&predicate).expect_err("invalid quote");
    let io_error = io.next_matching_line(&predicate).expect_err("invalid quote");
    assert_eq!(io_error.location(), expected.location());

    let mut push = ByteReader::with_options(FormatOptions::CSV, headerless())?;
    {
        let mut items = push.push(first)?;
        assert!(items.next_matching_line(&predicate)?.is_none());
    }
    let error = {
        let mut items = push.push(second)?;
        items.next_matching_line(&predicate).expect_err("invalid quote")
    };
    assert_eq!(error.kind(), expected.kind());
    assert_eq!(error.location(), expected.location());
    Ok(())
}

/// Records reduced to owned byte fields, so results compare across front ends.
type Rows = Vec<Vec<Vec<u8>>>;

/// A parse outcome reduced to what every front end must agree on: the recovered
/// rows, or the error kind, full location, and field name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Parsed(Rows),
    Failed {
        kind: ErrorKind,
        location: coseva::Location,
        field_name: Option<String>,
    },
}

impl Outcome {
    fn of(result: Result<Rows, Error>) -> Self {
        match result {
            Ok(rows) => Self::Parsed(rows),
            Err(error) => Self::Failed {
                kind: error.kind(),
                location: error.location(),
                field_name: error.field_name().map(str::to_owned),
            },
        }
    }
}

fn headerless() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn slice_rows(input: &[u8], format: FormatOptions) -> Result<Rows, Error> {
    common::parse_rows(input, format, headerless(), common::FrontEnd::Slice, common::ReadPath::Borrowed)
}

fn io_rows(input: &[u8], format: FormatOptions, buffer: usize) -> Result<Rows, Error> {
    common::parse_rows(
        input,
        format,
        headerless(),
        common::FrontEnd::Io(buffer),
        common::ReadPath::Borrowed,
    )
}

fn push_rows(input: &[u8], format: FormatOptions, chunk: usize) -> Result<Rows, Error> {
    common::parse_rows(
        input,
        format,
        headerless(),
        common::FrontEnd::Push(chunk.max(1)),
        common::ReadPath::Bytes,
    )
}

/// The scanning paths under test: eager paths (comment byte or
/// `BlankRecords::Skip`) inspect leading bytes before record parsing, whereas
/// the other configurations handle them lazily.
fn path_formats() -> Vec<(&'static str, FormatOptions)> {
    vec![
        ("fast", FormatOptions::CSV),
        ("eager-comment", FormatOptions::CSV.comment(Some(b'#'))),
        ("eager-blankskip", FormatOptions::CSV.blank_records(BlankRecords::Skip)),
        (
            "eager-comment-blankskip",
            FormatOptions::CSV.comment(Some(b'#')).blank_records(BlankRecords::Skip),
        ),
        ("trim", FormatOptions::CSV.trim(Whitespace::FIELDS)),
        ("permissive", FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE))),
    ]
}

/// Buffer and chunk sizes, including a one-byte size that cuts through the
/// three-byte mark across refills and a size that holds it whole.
const BUFFER_AND_CHUNK_SIZES: &[usize] = &[1, 2, 3, 4, 5, 64];

/// Documents built by prefixing a BOM onto a body, plus a couple of shapes that
/// place structural bytes immediately after the mark.
fn documents() -> Vec<(&'static str, Vec<u8>)> {
    let with_bom = |body: &[u8]| {
        let mut doc = BOM.to_vec();
        doc.extend_from_slice(body);
        doc
    };
    vec![
        ("plain", with_bom(b"a,b\nc,d\n")),
        ("quote-after-bom", with_bom(b"\"a\",b\nc,d\n")),
        ("comment-after-bom", with_bom(b"#note\na,b\n")),
        ("blank-after-bom", with_bom(b"\na,b\n")),
        ("bom-only", with_bom(b"")),
        ("bom-then-field", with_bom(b"solo\n")),
    ]
}

/// Every front end, path, buffer or chunk size, and policy agrees with the
/// slice oracle. Under `ReadBom::Reject`, a leading mark takes precedence over
/// downstream syntax (including `quote-after-bom` on eager paths) and fails
/// with `ErrorKind::RejectedBom` across every front end.
#[test]
fn every_front_end_agrees_on_bom_handling() {
    for (doc_name, document) in documents() {
        for (path_name, path) in path_formats() {
            for policy in [ReadBom::Detect, ReadBom::Preserve, ReadBom::Reject] {
                let format = path.read_bom(policy);
                let oracle = Outcome::of(slice_rows(&document, format));
                if policy == ReadBom::Reject {
                    assert!(
                        matches!(
                            &oracle,
                            Outcome::Failed {
                                kind: ErrorKind::RejectedBom,
                                ..
                            }
                        ),
                        "slice: doc={doc_name} path={path_name}, got {oracle:?}"
                    );
                }

                for &size in BUFFER_AND_CHUNK_SIZES {
                    let io = Outcome::of(io_rows(&document, format, size));
                    assert_eq!(
                        io, oracle,
                        "io disagreed with slice: doc={doc_name} path={path_name} \
                         policy={policy:?} buffer={size}"
                    );
                    let push = Outcome::of(push_rows(&document, format, size));
                    assert_eq!(
                        push, oracle,
                        "push disagreed with slice: doc={doc_name} path={path_name} \
                         policy={policy:?} chunk={size}"
                    );
                }
            }
        }
    }
}

/// The rejected-mark kind and location are identical across front ends, proving
/// the unified error contract rather than only a shared kind.
#[test]
fn rejected_bom_error_is_identical_across_front_ends() {
    let document = {
        let mut doc = BOM.to_vec();
        doc.extend_from_slice(b"a,b\n");
        doc
    };
    let format = FormatOptions::CSV.read_bom(ReadBom::Reject);

    let slice_error = SliceReader::with_options(&document, format, headerless()).expect_err("slice rejects the mark");

    let io_error = {
        let mut parser =
            IoReader::with_options(Cursor::new(document.clone()), format, headerless()).expect("io constructs; the mark is read lazily");
        drive_streaming_error(parser.next_line().and_then(|line| {
            let mut line = line.expect("positioned on the mark's record");
            line.read_byte_record_into(&mut ByteRecord::new())
        }))
    };

    let push_error = {
        let mut parser = ByteReader::with_options(format, headerless()).expect("push constructs");
        let mut items = parser.push(&document).expect("push");
        drive_streaming_error(items.next_line().and_then(|line| {
            let mut line = line.expect("positioned on the mark's record");
            line.read_byte_record_into(&mut ByteRecord::new())
        }))
    };

    for (label, error) in [("io", &io_error), ("push", &push_error)] {
        assert_eq!(error.kind(), slice_error.kind(), "{label} kind differs");
        assert_eq!(error.location(), slice_error.location(), "{label} location differs");
        assert_eq!(error.field_name(), slice_error.field_name(), "{label} field_name differs");
    }
    assert_eq!(slice_error.kind(), ErrorKind::RejectedBom);
}

fn drive_streaming_error(result: Result<(), Error>) -> Error {
    result.expect_err("a rejected mark must fail the read")
}

/// `Detect` strips a leading mark on every path and buffer/chunk size: no field
/// ever begins with the mark and the rows equal the BOM-free document's rows.
#[test]
fn detect_strips_the_leading_bom_on_every_path() {
    let body: &[u8] = b"a,b\nc,d\n";
    let mut with_bom = BOM.to_vec();
    with_bom.extend_from_slice(body);

    for (path_name, path) in path_formats() {
        let format = path.read_bom(ReadBom::Detect);
        let expected = slice_rows(body, format).expect("BOM-free body parses");
        for &size in BUFFER_AND_CHUNK_SIZES {
            let stripped = io_rows(&with_bom, format, size).expect("io parses");
            assert_eq!(stripped, expected, "io Detect path={path_name} buffer={size}");
            let pushed = push_rows(&with_bom, format, size).expect("push parses");
            assert_eq!(pushed, expected, "push Detect path={path_name} chunk={size}");
            assert!(
                !stripped[0][0].starts_with(BOM),
                "Detect left a mark path={path_name} buffer={size}"
            );
        }
    }
}

/// `Preserve` keeps a leading mark as the first field's opening bytes on every
/// path and buffer/chunk size.
#[test]
fn preserve_keeps_the_leading_bom_on_every_path() {
    let mut with_bom = BOM.to_vec();
    with_bom.extend_from_slice(b"a,b\nc,d\n");

    for (path_name, path) in path_formats() {
        let format = path.read_bom(ReadBom::Preserve);
        let oracle = slice_rows(&with_bom, format).expect("slice parses");
        assert!(oracle[0][0].starts_with(BOM), "Preserve dropped the mark path={path_name}");
        for &size in BUFFER_AND_CHUNK_SIZES {
            assert_eq!(
                io_rows(&with_bom, format, size).expect("io parses"),
                oracle,
                "io Preserve path={path_name} buffer={size}"
            );
            assert_eq!(
                push_rows(&with_bom, format, size).expect("push parses"),
                oracle,
                "push Preserve path={path_name} chunk={size}"
            );
        }
    }
}
