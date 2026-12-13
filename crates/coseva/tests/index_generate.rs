// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Indexed generation tests.
//!
//! Exercises `coseva::index::generate` and `coseva::index::generate_path`, which build a
//! persistent index while writing a document rather than by reparsing it
//! afterwards. The governing property is that the two routes must agree
//! exactly, so most tests here are differential.

use std::error::Error as StdError;
use std::io::{self, Cursor, Write};

use coseva::config::{EmitOptions, Escape, FormatOptions, Headers, Limits, ParseOptions, Quoting, ReadBom, RecordEnding, WriteBom};
use coseva::encoding::CsvEncode;
use coseva::index::{CsvIndex, IndexOptions};
use coseva::stream::adapters::SliceReader;
use coseva::{Error, ErrorKind, encode_to_vec};

#[derive(CsvEncode, Clone)]
struct City {
    name: String,
    pop: u32,
}

#[derive(CsvEncode)]
struct Value {
    value: String,
}

#[derive(CsvEncode, Clone)]
struct Mixed {
    first: String,
    count: u32,
    last: String,
}

#[derive(CsvEncode)]
struct Triple {
    a: String,
    b: String,
    c: String,
}

fn cities(count: u32) -> Vec<City> {
    (0..count)
        .map(|i| City {
            name: format!("City{i}"),
            pop: 1_000 + i,
        })
        .collect()
}

struct LyingWriter;

impl Write for LyingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len() + 1)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Generate a document and index, then rebuild the index by reparsing.
///
/// Returns the generated document, the index written during generation, and
/// the index recovered by indexing that document afterwards.
fn generated_and_reparsed<T: CsvEncode>(
    _tag: &str,
    values: Vec<T>,
    options: IndexOptions,
    encode: EmitOptions,
) -> Result<(Vec<u8>, CsvIndex, CsvIndex), Box<dyn StdError>> {
    let mut document = Vec::new();
    let index = coseva::index::generate(&mut document, Cursor::new(Vec::new()), values, options, encode)?;
    let generated = CsvIndex::load_from(Cursor::new(index.into_inner().into_inner()))?;
    let reparsed = CsvIndex::build(&document, options)?;

    Ok((document, generated, reparsed))
}

#[test]
fn a_generated_index_matches_one_built_by_reparsing() -> Result<(), Box<dyn StdError>> {
    // The whole point of indexing during generation is to avoid the reparse,
    // so the two must be indistinguishable.
    let (_, generated, reparsed) = generated_and_reparsed("match", cities(50), IndexOptions::default(), EmitOptions::new())?;
    assert_eq!(generated, reparsed);
    Ok(())
}

#[test]
fn a_generated_document_matches_the_ordinary_emitter() -> Result<(), Box<dyn StdError>> {
    // Indexing must not perturb the bytes that get written.
    let (document, _, _) = generated_and_reparsed("bytes", cities(50), IndexOptions::default(), EmitOptions::new())?;
    assert_eq!(document, encode_to_vec(cities(50), FormatOptions::CSV, EmitOptions::new())?);
    Ok(())
}

#[test]
fn a_generated_index_indexes_the_header_as_record_zero() -> Result<(), Box<dyn StdError>> {
    let (_, generated, _) = generated_and_reparsed("header", cities(3), IndexOptions::default(), EmitOptions::new())?;
    assert_eq!(generated.len(), 4);
    assert_eq!(generated.record_offset(0), Some(0));
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generated_offsets_address_the_right_records() -> Result<(), Box<dyn StdError>> {
    let dir = tempfile::Builder::new().prefix("seek").tempdir()?;
    let csv = dir.path().join("data.csv");
    let index = dir.path().join("data.idx");
    coseva::index::generate_path(&csv, &index, cities(20), IndexOptions::default(), EmitOptions::new())?;
    let document = std::fs::read(&csv)?;
    let generated = CsvIndex::load(&index)?;

    // Record zero is the header, so data record `i` is at index `i + 1`.
    for i in 0..20 {
        let offset = usize::try_from(generated.record_offset(i + 1).expect("an indexed data record"))?;
        assert!(
            document[offset..].starts_with(format!("City{i},{}\n", 1_000 + i).as_bytes()),
            "record {i} was indexed at the wrong offset"
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generating_replaces_a_link_at_the_index_path_with_a_private_file() -> Result<(), Box<dyn StdError>> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::Builder::new().prefix("link").tempdir()?;
    let csv = dir.path().join("data.csv");
    let index = dir.path().join("data.idx");
    let sentinel = dir.path().join("sentinel");
    std::fs::write(&sentinel, b"must not change")?;
    symlink(&sentinel, &index)?;

    coseva::index::generate_path(&csv, &index, cities(3), IndexOptions::default(), EmitOptions::new())?;
    assert_eq!(std::fs::read(&sentinel)?, b"must not change");
    let metadata = std::fs::symlink_metadata(&index)?;
    assert!(metadata.file_type().is_file());
    assert_eq!(metadata.permissions().mode() & 0o077, 0);
    assert_eq!(CsvIndex::load(&index)?.len(), 4);
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 3);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generating_rejects_equivalent_destinations_without_touching_them() -> Result<(), Box<dyn StdError>> {
    let dir = tempfile::tempdir()?;
    let csv = dir.path().join("data.csv");
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested)?;
    for existing in [false, true] {
        if existing {
            std::fs::write(&csv, b"must not change")?;
        }
        for index in [csv.clone(), nested.join("../data.csv")] {
            let error = coseva::index::generate_path(&csv, &index, cities(1), IndexOptions::default(), EmitOptions::new())
                .err()
                .unwrap();
            assert_eq!(error.kind(), ErrorKind::Configuration, "{index:?}");
            if existing {
                assert_eq!(std::fs::read(&csv)?, b"must not change");
            } else {
                assert!(!csv.exists());
            }
            assert_eq!(std::fs::read_dir(dir.path())?.count(), 1 + usize::from(existing));
        }
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generating_rejects_hard_linked_destinations_without_touching_them() -> Result<(), Box<dyn StdError>> {
    let dir = tempfile::tempdir()?;
    let csv = dir.path().join("data.csv");
    let index = dir.path().join("data.idx");
    std::fs::write(&csv, b"must not change")?;
    std::fs::hard_link(&csv, &index)?;
    let error = coseva::index::generate_path(&csv, &index, cities(1), IndexOptions::default(), EmitOptions::new())
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert_eq!(std::fs::read(&csv)?, b"must not change");
    assert_eq!(std::fs::read(&index)?, b"must not change");
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generating_rejects_symbolic_link_aliases_without_touching_them() -> Result<(), Box<dyn StdError>> {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir()?;
    let csv = dir.path().join("data.csv");
    let index = dir.path().join("data.idx");
    std::fs::write(&csv, b"must not change")?;
    symlink(&csv, &index)?;
    for (source, destination) in [(&csv, &index), (&index, &csv)] {
        let error = coseva::index::generate_path(source, destination, cities(1), IndexOptions::default(), EmitOptions::new())
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(std::fs::read(&csv)?, b"must not change");
        assert_eq!(std::fs::read(&index)?, b"must not change");
        assert!(std::fs::symlink_metadata(&index)?.file_type().is_symlink());
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 2);
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn destination_resolution_errors_preserve_existing_files() -> Result<(), Box<dyn StdError>> {
    let dir = tempfile::tempdir()?;
    let existing = dir.path().join("existing");
    std::fs::write(&existing, b"must not change")?;
    for invalid in [
        existing.join("child"),
        dir.path().join("missing/child"),
        std::path::PathBuf::new(),
        dir.path().join("bad\0name"),
    ] {
        for (source, index) in [(&invalid, &existing), (&existing, &invalid)] {
            let error = coseva::index::generate_path(source, index, cities(1), IndexOptions::default(), EmitOptions::new())
                .err()
                .unwrap();
            assert!(matches!(error.kind(), ErrorKind::Io(_)));
            assert_eq!(std::fs::read(&existing)?, b"must not change");
            assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generating_rejects_a_source_link_to_a_missing_index() -> Result<(), Box<dyn StdError>> {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir()?;
    let csv = dir.path().join("data.csv");
    let index = dir.path().join("data.idx");
    symlink("data.idx", &csv)?;
    let error = coseva::index::generate_path(&csv, &index, cities(1), IndexOptions::default(), EmitOptions::new())
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert!(!index.exists());
    assert_eq!(std::fs::read_link(&csv)?, std::path::Path::new("data.idx"));
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generation_rechecks_destinations_before_replacing_the_index() -> Result<(), Box<dyn StdError>> {
    let dir = tempfile::tempdir()?;
    let csv = dir.path().join("data.csv");
    let index = dir.path().join("data.idx");
    let values = std::iter::once_with(|| {
        std::fs::hard_link(&csv, &index).unwrap();
        City {
            name: "Boston".to_owned(),
            pop: 42,
        }
    });
    let error = coseva::index::generate_path(&csv, &index, values, IndexOptions::default(), EmitOptions::new())
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    let expected = encode_to_vec(
        [City {
            name: "Boston".to_owned(),
            pop: 42,
        }],
        FormatOptions::CSV,
        EmitOptions::new(),
    )?;
    assert_eq!(std::fs::read(&csv)?, expected);
    assert_eq!(std::fs::read(&index)?, expected);
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[cfg(windows)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generation_never_replaces_csv_bytes_through_new_case_aliases() -> Result<(), Box<dyn StdError>> {
    let dir = tempfile::tempdir()?;
    for (source, destination) in [("data.csv", "DATA.CSV"), ("data_\u{03B1}.csv", "DATA_\u{0391}.CSV")] {
        let csv = dir.path().join(source);
        let index = dir.path().join(destination);
        let error = coseva::index::generate_path(&csv, &index, cities(1), IndexOptions::default(), EmitOptions::new())
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        if csv.exists() {
            assert_eq!(
                std::fs::read(&csv)?,
                encode_to_vec(cities(1), FormatOptions::CSV, EmitOptions::new())?
            );
        }
    }
    Ok(())
}

#[test]
fn a_generated_index_validates_against_its_own_document() -> Result<(), Box<dyn StdError>> {
    // The index binds itself to the exact source bytes, so generation has to
    // compute the same hash the reparsing path would have.
    let (document, generated, _) = generated_and_reparsed("validate", cities(30), IndexOptions::default(), EmitOptions::new())?;
    generated.validate_source(&document)?;
    Ok(())
}

#[test]
fn embedded_newlines_do_not_break_generated_line_numbers() -> Result<(), Box<dyn StdError>> {
    // A quoted field may contain line feeds, so physical line numbers advance
    // by more than one per record and must still agree with the parser.
    let values = vec![
        City {
            name: "two\nlines".to_string(),
            pop: 1,
        },
        City {
            name: "three\nmore\nlines".to_string(),
            pop: 2,
        },
        City {
            name: "plain".to_string(),
            pop: 3,
        },
    ];
    let (_, generated, reparsed) = generated_and_reparsed("newlines", values, IndexOptions::default(), EmitOptions::new())?;
    assert_eq!(generated, reparsed);
    // Header on line 1, a two-line record, then a three-line record, so the
    // last record begins on line 7.
    assert_eq!(generated.record_line(3), Some(7));
    Ok(())
}

#[test]
fn a_generated_index_matches_when_a_byte_order_mark_is_written() -> Result<(), Box<dyn StdError>> {
    // The emitter normally splices the mark in front of the first record, which
    // would shift every offset already measured.
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.write_bom(WriteBom::Emit))
        .limits(coseva::config::Limits::DEFAULT);
    let (document, generated, reparsed) = generated_and_reparsed("bom", cities(20), options, EmitOptions::new())?;
    assert!(document.starts_with(b"\xEF\xBB\xBF"));
    assert_eq!(generated, reparsed);
    Ok(())
}

#[test]
fn generation_matches_encoding_and_build_for_each_bom_policy() -> Result<(), Box<dyn StdError>> {
    let encode = EmitOptions::new().headers(coseva::config::WriteHeaders::None);
    for read in [ReadBom::Detect, ReadBom::Preserve, ReadBom::Reject] {
        for (write, quoting, value) in [
            (WriteBom::Emit, Quoting::Necessary, None),
            (WriteBom::Emit, Quoting::Necessary, Some("plain")),
            (WriteBom::Emit, Quoting::Necessary, Some("quoted,field")),
            (WriteBom::Omit, Quoting::Raw, Some("\u{feff}plain")),
        ] {
            let format = FormatOptions::CSV.quoting(quoting).write_bom(write).read_bom(read);
            let options = IndexOptions::default().format(format);
            let values = value.map(|value| Value { value: value.to_owned() });
            let expected = encode_to_vec(value.map(|value| Value { value: value.to_owned() }), format, encode)?;
            let mut actual = Vec::new();
            let generated = coseva::index::generate(&mut actual, io::Cursor::new(Vec::new()), values, options, encode);
            match CsvIndex::build(&expected, options) {
                Ok(reparsed) => {
                    let stored = generated?.into_inner();
                    assert_eq!(actual, expected);
                    assert_eq!(CsvIndex::load_from(stored)?, reparsed);
                }
                Err(error) => {
                    assert_eq!(generated.err().ok_or("expected generation failure")?.kind(), error.kind());
                    assert_eq!(actual, [] as [u8; 0]);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn a_generated_index_matches_without_headers() -> Result<(), Box<dyn StdError>> {
    let (_, generated, reparsed) = generated_and_reparsed(
        "noheader",
        cities(20),
        IndexOptions::default(),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )?;
    assert_eq!(generated.len(), 20);
    assert_eq!(generated, reparsed);
    Ok(())
}

#[test]
fn a_generated_index_matches_for_crlf_documents() -> Result<(), Box<dyn StdError>> {
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.record_ending(RecordEnding::CrLf))
        .limits(coseva::config::Limits::DEFAULT);
    let (_, generated, reparsed) = generated_and_reparsed("crlf", cities(20), options, EmitOptions::new())?;
    assert_eq!(generated, reparsed);
    Ok(())
}

#[test]
fn a_generated_index_matches_across_many_buffer_drains() -> Result<(), Box<dyn StdError>> {
    // Offsets are measured against a buffer that is repeatedly drained, so a
    // tiny threshold is what exercises the bookkeeping.
    let (_, generated, reparsed) = generated_and_reparsed(
        "drain",
        cities(500),
        IndexOptions::default(),
        EmitOptions::new().output_chunk_size(std::num::NonZeroUsize::new(8).expect("non-zero")),
    )?;
    assert_eq!(generated.len(), 501);
    assert_eq!(generated, reparsed);
    Ok(())
}

#[test]
fn an_empty_generation_still_indexes_the_header() -> Result<(), Box<dyn StdError>> {
    let (_, generated, reparsed) = generated_and_reparsed("empty", Vec::<City>::new(), IndexOptions::default(), EmitOptions::new())?;
    assert_eq!(generated.len(), 1);
    assert_eq!(generated, reparsed);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn generation_rejects_an_invalid_format_without_touching_existing_files() {
    let dir = tempfile::Builder::new().prefix("badfmt").tempdir().expect("temp directory");
    let source = dir.path().join("data.csv");
    std::fs::write(&source, b"existing,record\n").expect("existing CSV");
    let error = coseva::index::generate_path(
        &source,
        dir.path().join("data.idx"),
        cities(1),
        IndexOptions::new().format(FormatOptions::CSV.delimiter(b'"')),
        EmitOptions::new(),
    )
    .expect_err("a delimiter matching the quote byte is invalid");
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert_eq!(std::fs::read(source).expect("unchanged CSV"), b"existing,record\n");
}

#[test]
fn generation_enforces_the_stored_parser_limits() {
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::new(4, 2, 1));
    let error = coseva::index::generate(
        io::Cursor::new(Vec::<u8>::new()),
        io::Cursor::new(Vec::<u8>::new()),
        [Value {
            value: "oversized".to_owned(),
        }],
        options,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .expect_err("generated records must obey the index parser limits");
    assert!(matches!(
        error.kind(),
        ErrorKind::RecordTooLarge { .. } | ErrorKind::FieldTooLarge { .. }
    ));
}

#[test]
fn generation_rejects_a_record_with_too_many_fields() {
    // The reused validator is pinned to `FieldCount::MatchFirst` rather than
    // the engine's default `Flexible`, since that is what disqualifies the
    // owned-parser fast path `reset` would otherwise re-arm unsafely (see
    // `RecordValidator`). This confirms the substitution still enforces
    // `Limits::max_fields` on every record rather than silently waiving it.
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::new(
        Limits::DEFAULT.max_record_bytes,
        Limits::DEFAULT.max_field_bytes,
        2,
    ));
    let error = coseva::index::generate(
        io::Cursor::new(Vec::<u8>::new()),
        io::Cursor::new(Vec::<u8>::new()),
        [Triple {
            a: "x".to_owned(),
            b: "y".to_owned(),
            c: "z".to_owned(),
        }],
        options,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .expect_err("a three-field record exceeds a two-field limit");
    assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 2 });
}

#[test]
fn generation_rejects_an_oversized_field_after_earlier_records_reused_the_validator() {
    // The validator is reset and reused between records, so the field-byte
    // check must still fire on a later record even after several short ones
    // already validated successfully on the same parser instance.
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::new(1024, 8, 16));
    let error = coseva::index::generate(
        io::Cursor::new(Vec::<u8>::new()),
        io::Cursor::new(Vec::<u8>::new()),
        [
            Value { value: "ok".to_owned() },
            Value { value: "fine".to_owned() },
            Value {
                value: "way too long for the field limit".to_owned(),
            },
        ],
        options,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .expect_err("a field exceeding the byte limit must still be rejected after reuse");
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 8 });
}

#[test]
fn generation_rejects_raw_quoting_ambiguity_after_several_valid_records() {
    // Proves the reused validator's per-record `reset` does not mask
    // ambiguity detection for a later record: several unambiguous records
    // validate first, then one whose encoded form is genuinely ambiguous
    // under `Quoting::Raw` must still be caught on the very same parser.
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.quoting(Quoting::Raw))
        .limits(Limits::DEFAULT);
    let error = coseva::index::generate(
        io::Cursor::new(Vec::<u8>::new()),
        io::Cursor::new(Vec::<u8>::new()),
        [
            Value { value: "plain".to_owned() },
            Value {
                value: "another".to_owned(),
            },
            Value { value: "a\nb".to_owned() },
        ],
        options,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .expect_err("an ambiguous record must be rejected even after prior successful reuse");
    assert_eq!(error.kind(), ErrorKind::Encode);
}

#[test]
fn generation_validator_reuse_matches_reparsing_across_varied_record_shapes() -> Result<(), Box<dyn StdError>> {
    // Alternates tiny, huge, quoted, embedded-newline and empty fields in one
    // call so the same `PushParser` is reset between very differently shaped
    // records. If reuse ever leaked state between records, this would drift
    // from the independently reparsed index.
    let values = vec![
        City {
            name: String::new(),
            pop: 0,
        },
        City {
            name: "x".repeat(10_000),
            pop: 1,
        },
        City {
            name: "has,a,comma".to_string(),
            pop: 2,
        },
        City {
            name: "quoted \"word\"".to_string(),
            pop: 3,
        },
        City {
            name: "embedded\nnewline".to_string(),
            pop: 4,
        },
        City {
            name: "tiny".to_string(),
            pop: 5,
        },
    ];
    let (_, generated, reparsed) = generated_and_reparsed("shapes", values, IndexOptions::default(), EmitOptions::new())?;
    assert_eq!(generated, reparsed);
    Ok(())
}

/// Dialects whose fast validator takes a different scanning route: MySQL
/// escapes, backslash escapes inside quotes, a non-newline record terminator,
/// escapes without quotes, and tab-separated values.
const SCANNER_MODES: [(&str, FormatOptions); 5] = [
    ("mysql", FormatOptions::MYSQL),
    ("backslash", FormatOptions::CSV.escape(Escape::Backslash(b'\\'))),
    ("semicolon_ending", FormatOptions::CSV.record_ending(RecordEnding::Byte(b';'))),
    (
        "unquoted_escape",
        FormatOptions::CSV.escape(Escape::Unquoted(b'\\')).quoting(Quoting::Never),
    ),
    ("tsv", FormatOptions::TSV),
];

/// Values holding the quote, the escape, each delimiter, `;`, `\r`, and `\n`,
/// alone and inside other text.
const AWKWARD_VALUES: [&str; 20] = [
    "",
    "plain",
    "\"",
    "say \"hi\"",
    "\\",
    "back\\slash",
    "trailing\\",
    "\\N",
    ",",
    "a,b",
    "\t",
    "a\tb",
    ";",
    "a;b",
    "\r",
    "a\rb",
    "\n",
    "two\nlines",
    "\r\n",
    "all \",;\t\\\r\n at once",
];

/// Every ordered pair of awkward values, so each value meets each other value
/// both in a middle column and in the last column, which ends the record.
fn awkward_rows() -> Vec<Mixed> {
    let mut rows = Vec::new();
    let mut count = 0;
    for (first_index, first) in AWKWARD_VALUES.iter().enumerate() {
        for (second_index, second) in AWKWARD_VALUES.iter().enumerate() {
            if cfg!(miri) && second_index != (first_index + 1) % AWKWARD_VALUES.len() {
                continue;
            }
            rows.push(Mixed {
                first: first.to_string(),
                count,
                last: second.to_string(),
            });
            count += 1;
        }
    }
    rows
}

/// Generate a document and index in memory.
fn generate_in_memory(values: Vec<Mixed>, options: IndexOptions) -> Result<(Vec<u8>, CsvIndex), Error> {
    let mut document = Vec::new();
    let reader = coseva::index::generate(&mut document, io::Cursor::new(Vec::new()), values, options, EmitOptions::new())?;
    let stored = reader.into_inner().into_inner();
    let index = CsvIndex::load_from(io::Cursor::new(stored))?;
    Ok((document, index))
}

/// The longest record in `document`, in bytes including its terminator.
fn longest_record(index: &CsvIndex, document: &[u8]) -> usize {
    let document_len = u64::try_from(document.len()).expect("a small document");
    let mut longest = 0;
    for record in 0..index.len() {
        let start = index.record_offset(record).expect("an indexed record");
        let end = index.record_offset(record + 1).unwrap_or(document_len);
        longest = longest.max(usize::try_from(end - start).expect("a small record"));
    }
    longest
}

#[test]
fn generated_indexes_match_reparsing_in_every_scanner_mode() -> Result<(), Box<dyn StdError>> {
    for (tag, format) in SCANNER_MODES {
        let rows = awkward_rows();
        let count = rows.len();
        let options = IndexOptions::new().format(format).limits(Limits::DEFAULT);
        let (document, generated, reparsed) = generated_and_reparsed(tag, rows, options, EmitOptions::new())?;
        assert_eq!(generated.len(), count + 1, "{tag}");
        assert_eq!(generated, reparsed, "{tag}");

        // Every record must survive the trip through the parser unchanged.
        let mut decoded = Vec::new();
        let mut parser = SliceReader::with_options(&document, format, ParseOptions::new().headers(Headers::None))?;
        while let Some(mut line) = parser.next_line()? {
            let record = line.record()?;
            decoded.push(
                (0..record.len())
                    .map(|index| record.get(index).map(<[u8]>::to_vec).unwrap_or_default())
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(decoded.len(), count + 1, "{tag}");
        for (row, fields) in awkward_rows().iter().zip(&decoded[1..]) {
            assert_eq!(
                fields,
                &[
                    row.first.as_bytes().to_vec(),
                    row.count.to_string().into_bytes(),
                    row.last.as_bytes().to_vec(),
                ],
                "{tag}"
            );
        }
    }
    Ok(())
}

#[test]
fn generated_limit_checks_match_reparsing_in_every_scanner_mode() {
    // Sweep each limit across the sizes the document actually has, so every
    // boundary is crossed in both directions, and require generation to fail
    // exactly when reparsing the complete document fails.
    for (tag, format) in SCANNER_MODES {
        let (document, full) = generate_in_memory(awkward_rows(), IndexOptions::new().format(format).limits(Limits::DEFAULT))
            .expect("generation within the default limits");
        let longest = longest_record(&full, &document);
        let mut limits = Vec::new();
        for bytes in 1..=longest + 1 {
            limits.push(Limits::new(bytes, Limits::DEFAULT.max_field_bytes, Limits::DEFAULT.max_fields));
            limits.push(Limits::new(Limits::DEFAULT.max_record_bytes, bytes - 1, Limits::DEFAULT.max_fields));
        }
        for fields in 0..=4 {
            limits.push(Limits::new(
                Limits::DEFAULT.max_record_bytes,
                Limits::DEFAULT.max_field_bytes,
                fields,
            ));
        }
        for limits in limits {
            let options = IndexOptions::new().format(format).limits(limits);
            let generated = generate_in_memory(awkward_rows(), options);
            let reparsed = CsvIndex::build(&document, options);
            match (generated, reparsed) {
                (Ok((generated_document, generated)), Ok(reparsed)) => {
                    assert_eq!(generated_document, document, "{tag} {limits:?}");
                    assert_eq!(generated, reparsed, "{tag} {limits:?}");
                }
                (Err(generated), Err(reparsed)) => {
                    assert_eq!(generated.kind(), reparsed.kind(), "{tag} {limits:?}");
                }
                (generated, reparsed) => panic!(
                    "{tag} {limits:?}: generation gave {:?}, reparsing gave {:?}",
                    generated.map(|(_, index)| index),
                    reparsed
                ),
            }
        }
    }
}

#[test]
fn generation_rejects_one_value_that_parses_as_multiple_records() {
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.quoting(Quoting::Raw))
        .limits(Limits::DEFAULT);
    let error = coseva::index::generate(
        io::Cursor::new(Vec::<u8>::new()),
        io::Cursor::new(Vec::<u8>::new()),
        [Value { value: "a\nb".to_owned() }],
        options,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .expect_err("one encoded value cannot create two parser-visible records");
    assert_eq!(error.kind(), ErrorKind::Encode);
}

#[test]
fn generation_rejects_one_value_that_parses_only_as_a_comment() {
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.comment(Some(b'#')).quoting(Quoting::Raw))
        .limits(Limits::DEFAULT);
    let error = coseva::index::generate(
        io::Cursor::new(Vec::<u8>::new()),
        io::Cursor::new(Vec::<u8>::new()),
        [Value {
            value: "#hidden".to_owned(),
        }],
        options,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .expect_err("one encoded value cannot disappear from the parser-visible index");
    assert_eq!(error.kind(), ErrorKind::Encode);
}

#[test]
fn generation_rejects_a_writer_that_reports_too_many_bytes() {
    let error = coseva::index::generate(
        LyingWriter,
        std::io::Cursor::new(Vec::<u8>::new()),
        cities(1),
        IndexOptions::default(),
        EmitOptions::new(),
    )
    .expect_err("a writer cannot accept more bytes than it was given");
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::InvalidData));
}

/// An index sink that refuses every write but is otherwise a working file.
#[derive(Debug, Default)]
struct RefusingWriter(io::Cursor<Vec<u8>>);

impl Write for RefusingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "refused"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Read for RefusingWriter {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl io::Seek for RefusingWriter {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}

#[test]
fn generation_rejects_a_non_empty_index_before_writing_the_document() {
    let mut output = Vec::new();
    let mut index = io::Cursor::new(vec![0xAA; 4096]);
    let error = coseva::index::generate(&mut output, &mut index, cities(3), IndexOptions::default(), EmitOptions::new())
        .expect_err("stale index bytes must be rejected");
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert!(error.to_string().contains("index destination must be empty"), "{error}");
    assert!(output.is_empty(), "nothing may be written to the document");
    assert_eq!(index.into_inner(), vec![0xAA; 4096]);
}

/// A generation writes one index entry per record as it goes, so a sink that
/// fails partway must surface that failure rather than finish with a
/// truncated index. Headers are disabled so that the failure lands on a data
/// record's entry rather than the header's, and enough records are written
/// that the buffered entry writer drains to the sink mid-run rather than only
/// at the close.
#[test]
fn generation_reports_an_index_sink_that_fails_on_a_data_record() {
    let error = coseva::index::generate(
        io::Cursor::new(Vec::<u8>::new()),
        RefusingWriter::default(),
        cities(2_000),
        IndexOptions::default(),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .expect_err("the index sink refuses every write");
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
}
