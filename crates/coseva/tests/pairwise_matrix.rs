// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deterministic pairwise covering array over the format, parse, and emit
//! option space.
//!
//! A full Cartesian product of every option would be unmaintainable and slow,
//! so this suite instead builds a *pairwise* (2-way) covering array: a small
//! set of configurations in which every pair of option values from any two
//! option groups appears together in at least one configuration. That is the
//! coverage strength interaction bugs are found at, without the explosion.
//!
//! The array is generated deterministically ([`pairwise`], a fixed greedy
//! construction over an ordered pair set), so a failure always reproduces and a
//! regression can be pinned to a specific row. Every generated row is a *valid*
//! configuration (byte roles are chosen so [`FormatOptions::invalidity`] is
//! `None`); [`invalid_configurations_are_rejected`] enumerates the invalid side
//! separately and asserts the exact documented configuration error for each.
//!
//! For every valid row the suite asserts that:
//!
//! * the three writers ([`BytesWriter`], [`IoWriter`], [`RecordWriter`]) encode
//!   the fixed record set to byte-identical output;
//! * the three reader front ends ([`SliceReader`], [`coseva::stream::adapters::IoReader`],
//!   [`coseva::stream::ByteReader`], the last over several chunk seams) agree on
//!   the parse [`Outcome`] for both BOM-free round-trip documents and any
//!   BOM-prefixed document emitted by the row; and
//! * the BOM-free format (`WriteBom::Omit`) round-trips (emit then parse)
//!   without data loss.
//!
//! Exhaustive BOM read-policy edge cases across buffer sizes and scanning paths
//! live in `bom_matrix.rs`.
//!
//! [`static_and_dynamic_parsers_agree`] and (under the `parallel` feature)
//! [`parallel_parser_agrees_with_slice`] cover the specialized subsets.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use bytesbuf::mem::GlobalPool;
use coseva::config::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Limits, Nulls, ParseOptions, Quoting, ReadBom,
    RecordEnding, Recovery, Syntax, Whitespace, WriteBom, WriteHeaders,
};
use coseva::stream::RecordWriter;
use coseva::stream::adapters::{BytesWriter, IoWriter, SliceReader};
use coseva::{ByteRecord, Error, ErrorKind};
mod common;

/// Records reduced to plain bytes, so results from different parsers compare.
type Rows = Vec<Vec<Vec<u8>>>;

/// The fixed, benign record set every row emits and round-trips.
///
/// Deliberately free of delimiters, quotes, newlines, leading/trailing spaces,
/// comment leaders, and NULL sentinels, so it encodes and decodes losslessly
/// under every valid policy. Any round-trip difference is then attributable to
/// the configuration under test rather than to the payload.
const BENIGN: [[&[u8]; 2]; 3] = [[b"alpha", b"bravo"], [b"charlie", b"delta"], [b"echo", b"foxtrot"]];

/// A parse outcome reduced to what every front end must agree on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Parsed(Rows),
    Failed(ErrorKind),
}

impl Outcome {
    fn from_result(result: Result<Rows, Error>) -> Self {
        match result {
            Ok(rows) => Self::Parsed(rows),
            Err(error) => Self::Failed(error.kind()),
        }
    }
}

fn parse_slice(input: &[u8], format: FormatOptions, options: ParseOptions) -> Result<Rows, Error> {
    common::parse_rows(input, format, options, common::FrontEnd::Slice, common::ReadPath::Borrowed)
}

fn parse_streaming(input: &[u8], format: FormatOptions, options: ParseOptions, buffer: NonZeroUsize) -> Result<Rows, Error> {
    common::parse_rows(
        input,
        format,
        options,
        common::FrontEnd::Io(buffer.get()),
        common::ReadPath::Borrowed,
    )
}

fn parse_push(input: &[u8], format: FormatOptions, options: ParseOptions, chunk: NonZeroUsize) -> Result<Rows, Error> {
    common::parse_rows(input, format, options, common::FrontEnd::Push(chunk.get()), common::ReadPath::Bytes)
}

fn emit_vec(records: &[[&[u8]; 2]], format: FormatOptions, emit: EmitOptions) -> Vec<u8> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(format, emit, &memory).expect("valid writer");
    for record in records {
        writer.push(*record).expect("vec emit");
    }
    writer.finish_vec().expect("finish")
}

fn emit_io(records: &[[&[u8]; 2]], format: FormatOptions, emit: EmitOptions, buffer: NonZeroUsize) -> Vec<u8> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::new(), format, emit.output_chunk_size(buffer), &memory).expect("valid writer");
    for record in records {
        writer.push(*record).expect("io emit");
    }
    writer.finish().expect("finish");
    writer.into_inner().expect("finished writer")
}

fn emit_push(records: &[[&[u8]; 2]], format: FormatOptions, emit: EmitOptions) -> Vec<u8> {
    let memory = GlobalPool::new();
    let mut writer = RecordWriter::with_options(format, emit, &memory).expect("valid writer");
    let mut out = Vec::new();
    for record in records {
        for chunk in writer.push(*record).expect("push emit") {
            out.extend_from_slice(&chunk.to_vec());
        }
    }
    if let Some(chunk) = writer.finish().expect("finish") {
        out.extend_from_slice(&chunk.to_vec());
    }
    out
}

// Each option group (pairwise factor) lists individually valid values. Byte
// roles are chosen from mutually distinct bytes so that every combination
// materializes into a valid configuration; `valid_matrix_rows_are_all_accepted`
// proves this.

const SEP: usize = 0;
const QUOTE: usize = 1;
const POLICY: usize = 2;
const COMMENT: usize = 3;
const TRIM: usize = 4;
const BLANK: usize = 5;
const SYNTAX: usize = 6;
const READBOM: usize = 7;
const WRITEBOM: usize = 8;
const SKIP: usize = 9;
const HEADERS: usize = 10;
const FIELDCOUNT: usize = 11;
const LIMITS: usize = 12;
const BUFCAP: usize = 13;

#[cfg(feature = "multibyte")]
const SEP_COUNT: usize = 6;
#[cfg(not(feature = "multibyte"))]
const SEP_COUNT: usize = 5;

/// Sizes of each factor, in factor-index order.
fn factor_sizes() -> Vec<usize> {
    let mut sizes = vec![0usize; 14];
    sizes[SEP] = SEP_COUNT;
    sizes[QUOTE] = 2;
    sizes[POLICY] = 9;
    sizes[COMMENT] = 3;
    sizes[TRIM] = 5;
    sizes[BLANK] = 2;
    sizes[SYNTAX] = 5;
    sizes[READBOM] = 3;
    sizes[WRITEBOM] = 2;
    sizes[SKIP] = 2;
    sizes[HEADERS] = 3;
    sizes[FIELDCOUNT] = 3;
    sizes[LIMITS] = 2;
    sizes[BUFCAP] = 4;
    sizes
}

#[derive(Clone, Copy)]
enum HeadersKind {
    None,
    First,
    Provided,
}

/// A fully materialized configuration derived from one covering-array row.
struct Case {
    format: FormatOptions,
    headers: HeadersKind,
    field_count: FieldCount,
    limits: Limits,
    parse_buffer: NonZeroUsize,
    emit_buffer: NonZeroUsize,
    chunk: NonZeroUsize,
    write_bom_emit: bool,
}

impl Case {
    fn parse_options(&self) -> ParseOptions {
        let headers = match self.headers {
            HeadersKind::None => Headers::None,
            HeadersKind::First => Headers::FirstRecord,
            HeadersKind::Provided => Headers::Provided(ByteRecord::from_iter([b"h0".as_slice(), b"h1".as_slice()])),
        };
        ParseOptions::new()
            .headers(headers)
            .field_count(self.field_count)
            .limits(self.limits)
    }

    fn emit_options(&self) -> EmitOptions {
        EmitOptions::new().headers(WriteHeaders::None).field_count(self.field_count)
    }

    /// The records a lossless round-trip is expected to reproduce.
    fn expected_rows(&self) -> Rows {
        let start = match self.headers {
            HeadersKind::First => 1,
            HeadersKind::None | HeadersKind::Provided => 0,
        };
        BENIGN[start..]
            .iter()
            .map(|record| record.iter().map(|f| f.to_vec()).collect())
            .collect()
    }
}

fn apply_sep(format: FormatOptions, value: usize) -> FormatOptions {
    match value {
        0 => format.delimiter(b',').record_ending(RecordEnding::Newline),
        1 => format.delimiter(b';').record_ending(RecordEnding::Newline),
        2 => format.delimiter(b'\t').record_ending(RecordEnding::Newline),
        3 => format.delimiter(b'|').record_ending(RecordEnding::CrLf),
        4 => format.delimiter(b',').record_ending(RecordEnding::Byte(0x1e)),
        #[cfg(feature = "multibyte")]
        5 => format.delimiter_sequence(b"||").record_ending_sequence(b"\r\n"),
        other => unreachable!("sep value {other}"),
    }
}

fn apply_quote(format: FormatOptions, value: usize) -> FormatOptions {
    match value {
        0 => format.quote(b'"'),
        1 => format.quote(b'\''),
        other => unreachable!("quote value {other}"),
    }
}

/// The escape / quoting / NULL triples, together covering every escape, every
/// quoting policy, and every NULL policy in a valid combination.
fn apply_policy(format: FormatOptions, value: usize) -> FormatOptions {
    let (escape, quoting, nulls) = match value {
        0 => (Escape::DoubleQuote, Quoting::Necessary, Nulls::None),
        1 => (Escape::DoubleQuote, Quoting::Always, Nulls::PostgresCsv),
        2 => (Escape::DoubleQuote, Quoting::Never, Nulls::None),
        3 => (Escape::DoubleQuote, Quoting::NonNumeric, Nulls::PostgresCsv),
        4 => (Escape::DoubleQuote, Quoting::Raw, Nulls::None),
        5 => (Escape::Backslash(b'\\'), Quoting::Necessary, Nulls::None),
        6 => (Escape::Backslash(b'\\'), Quoting::Never, Nulls::None),
        7 => (Escape::Mysql, Quoting::Never, Nulls::Mysql),
        8 => (Escape::Unquoted(b'\\'), Quoting::Never, Nulls::None),
        other => unreachable!("policy value {other}"),
    };
    format.escape(escape).quoting(quoting).nulls(nulls)
}

fn apply_comment(format: FormatOptions, value: usize) -> FormatOptions {
    match value {
        0 => format.comment(None),
        1 => format.comment(Some(b'#')),
        2 => format.comment(Some(b'~')),
        other => unreachable!("comment value {other}"),
    }
}

fn apply_trim(format: FormatOptions, value: usize) -> FormatOptions {
    let trim = match value {
        0 => Whitespace::NONE,
        1 => Whitespace::FIELDS,
        2 => Whitespace::HEADERS,
        3 => Whitespace::ALL,
        4 => Whitespace::ALL.unquoted_only(),
        other => unreachable!("trim value {other}"),
    };
    format.trim(trim)
}

fn apply_blank(format: FormatOptions, value: usize) -> FormatOptions {
    let blank = match value {
        0 => BlankRecords::Preserve,
        1 => BlankRecords::Skip,
        other => unreachable!("blank value {other}"),
    };
    format.blank_records(blank)
}

/// Strict, plus each recovery flag. Every variant keeps quoting enabled so a
/// quote-producing policy stays valid.
fn apply_syntax(format: FormatOptions, value: usize) -> FormatOptions {
    let syntax = match value {
        0 => Syntax::Strict,
        1 => Syntax::Compatible(Recovery::NONE.union(Recovery::QUOTING)),
        2 => Syntax::Compatible(Recovery::NONE.union(Recovery::QUOTING).union(Recovery::UNQUOTED_QUOTES)),
        3 => Syntax::Compatible(Recovery::NONE.union(Recovery::QUOTING).union(Recovery::ANY_BACKSLASH_ESCAPE)),
        4 => Syntax::Compatible(
            Recovery::NONE
                .union(Recovery::QUOTING)
                .union(Recovery::TRAILING_WHITESPACE_AFTER_QUOTE),
        ),
        other => unreachable!("syntax value {other}"),
    };
    format.syntax(syntax)
}

fn read_bom(value: usize) -> ReadBom {
    match value {
        0 => ReadBom::Detect,
        1 => ReadBom::Preserve,
        2 => ReadBom::Reject,
        other => unreachable!("readbom value {other}"),
    }
}

fn field_count(value: usize) -> FieldCount {
    match value {
        0 => FieldCount::Flexible,
        1 => FieldCount::MatchFirst,
        2 => FieldCount::Exact(2),
        other => unreachable!("fieldcount value {other}"),
    }
}

fn limits(value: usize) -> Limits {
    match value {
        0 => Limits::DEFAULT,
        1 => Limits::new(4096, 1024, 64),
        other => unreachable!("limits value {other}"),
    }
}

/// Parse buffer, emit buffer, and push chunk size for a buffer capacity value, chosen to
/// exercise tiny refill and chunk seams as well as a comfortable capacity.
fn bufcap(value: usize) -> (NonZeroUsize, NonZeroUsize, NonZeroUsize) {
    const fn nz(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("buffer capacity is non-zero")
    }
    match value {
        0 => (nz(1), nz(1), nz(1)),
        1 => (nz(2), nz(3), nz(2)),
        2 => (nz(7), nz(5), nz(3)),
        3 => (nz(64), nz(64), nz(64)),
        other => unreachable!("bufcap value {other}"),
    }
}

fn materialize(row: &[usize]) -> Case {
    let mut format = FormatOptions::CSV;
    format = apply_sep(format, row[SEP]);
    format = apply_quote(format, row[QUOTE]);
    format = apply_policy(format, row[POLICY]);
    format = apply_comment(format, row[COMMENT]);
    format = apply_trim(format, row[TRIM]);
    format = apply_blank(format, row[BLANK]);
    format = apply_syntax(format, row[SYNTAX]);
    format = format.read_bom(read_bom(row[READBOM]));
    let write_bom_emit = row[WRITEBOM] == 1;
    format = format.write_bom(if write_bom_emit { WriteBom::Emit } else { WriteBom::Omit });
    format = format.initial_space(if row[SKIP] == 1 {
        InitialSpace::Skip
    } else {
        InitialSpace::Preserve
    });

    let headers = match row[HEADERS] {
        0 => HeadersKind::None,
        1 => HeadersKind::First,
        2 => HeadersKind::Provided,
        other => unreachable!("headers value {other}"),
    };
    let (parse_buffer, emit_buffer, chunk) = bufcap(row[BUFCAP]);

    Case {
        format,
        headers,
        field_count: field_count(row[FIELDCOUNT]),
        limits: limits(row[LIMITS]),
        parse_buffer,
        emit_buffer,
        chunk,
        write_bom_emit,
    }
}

/// Build a pairwise covering array for factors of the given sizes.
///
/// Deterministic greedy construction: repeatedly take the lowest still-uncovered
/// value pair, seed a new row with it, then fill the remaining factors by
/// greedily choosing, for each, the value that covers the most currently
/// uncovered pairs (ties broken toward the lowest value). Each row removes at
/// least its seed pair, so the loop terminates; the result covers every pair
/// that [`forbidden`] allows, and holds none it forbids.
fn pairwise(sizes: &[usize]) -> Vec<Vec<usize>> {
    let n = sizes.len();
    let mut uncovered = allowed_pairs(sizes);

    let mut rows: Vec<Vec<usize>> = Vec::new();
    while let Some(&(seed_fa, seed_va, seed_fb, seed_vb)) = uncovered.iter().next() {
        let mut row = vec![usize::MAX; n];
        row[seed_fa] = seed_va;
        row[seed_fb] = seed_vb;

        for f in 0..n {
            if row[f] != usize::MAX {
                continue;
            }
            let mut best_value = 0;
            let mut best_gain = -1i64;
            for value in 0..sizes[f] {
                let mut gain = 0i64;
                for (g, &fixed) in row.iter().enumerate() {
                    if g == f || fixed == usize::MAX {
                        continue;
                    }
                    let pair = if g < f { (g, fixed, f, value) } else { (f, value, g, fixed) };
                    if forbidden(pair) {
                        gain = i64::MIN;
                        break;
                    }
                    if uncovered.contains(&pair) {
                        gain += 1;
                    }
                }
                if gain > best_gain {
                    best_gain = gain;
                    best_value = value;
                }
            }
            row[f] = best_value;
        }

        for fa in 0..n {
            for fb in (fa + 1)..n {
                uncovered.remove(&(fa, row[fa], fb, row[fb]));
            }
        }
        rows.push(row);
    }
    rows
}

/// Every value pair across two factors, less those [`forbidden`] rules out.
fn allowed_pairs(sizes: &[usize]) -> BTreeSet<(usize, usize, usize, usize)> {
    let mut pairs = BTreeSet::new();
    for fa in 0..sizes.len() {
        for fb in (fa + 1)..sizes.len() {
            for va in 0..sizes[fa] {
                for vb in 0..sizes[fb] {
                    if !forbidden((fa, va, fb, vb)) {
                        pairs.insert((fa, va, fb, vb));
                    }
                }
            }
        }
    }
    pairs
}

/// Whether two factor values cannot share a row because together they make
/// the format invalid.
///
/// Every other factor pair is independently valid by construction. Skipping
/// blank records (`BLANK == 1`) is invalid with any policy that uses
/// `Quoting::Never` (policies 2, 6, 7, 8) or `Nulls::PostgresCsv` (policies
/// 1, 3), because those policies write a lone empty field or NULL as a blank
/// record that skipping would silently drop.
const fn forbidden((fa, va, fb, vb): (usize, usize, usize, usize)) -> bool {
    fa == POLICY && fb == BLANK && vb == 1 && matches!(va, 1 | 2 | 3 | 6 | 7 | 8)
}

/// The valid covering array, generated once per call from the factor sizes.
fn valid_matrix() -> Vec<Vec<usize>> {
    pairwise(&factor_sizes())
}

#[test]
fn pairwise_array_covers_every_pair_and_stays_small() {
    let sizes = factor_sizes();
    let rows = pairwise(&sizes);

    let mut required = allowed_pairs(&sizes);
    for row in &rows {
        for fa in 0..sizes.len() {
            for fb in (fa + 1)..sizes.len() {
                required.remove(&(fa, row[fa], fb, row[fb]));
            }
        }
    }
    assert!(required.is_empty(), "uncovered pairs remain: {required:?}");

    // Loose compression smoke check: exact pair coverage is asserted above,
    // while this ratio only catches a generator regression that stops
    // compressing well below exhaustive Cartesian enumeration (not a fixed
    // runtime budget).
    let cartesian: usize = sizes.iter().product();
    assert!(
        rows.len() < cartesian / 1000,
        "covering array is not far smaller than the {cartesian}-row product: {} rows",
        rows.len()
    );
}

#[test]
fn valid_matrix_rows_are_all_accepted() {
    for row in valid_matrix() {
        let case = materialize(&row);
        assert!(
            case.format.invalidity().is_none(),
            "row {row:?} materialized to an invalid format: {:?}",
            case.format.invalidity()
        );
    }
}

#[test]
fn emitters_agree_on_every_valid_row() {
    const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
    for row in valid_matrix() {
        let case = materialize(&row);
        let from_vec = emit_vec(&BENIGN, case.format, case.emit_options());
        let from_io = emit_io(&BENIGN, case.format, case.emit_options(), case.emit_buffer);
        let from_push = emit_push(&BENIGN, case.format, case.emit_options());
        assert_eq!(from_vec, from_io, "vec vs io emitter differ for row {row:?}");
        assert_eq!(from_vec, from_push, "vec vs push emitter differ for row {row:?}");
        assert_eq!(
            from_vec.starts_with(&BOM),
            case.write_bom_emit,
            "BOM presence did not follow WriteBom for row {row:?}"
        );
    }
}

#[test]
fn front_ends_agree_and_round_trip_on_every_valid_row() {
    for row in valid_matrix() {
        let case = materialize(&row);
        // Emit a BOM-free document so every row round-trips cleanly.
        let clean_format = case.format.write_bom(WriteBom::Omit);
        let document = emit_vec(&BENIGN, clean_format, case.emit_options());
        common::assert_snapshot_parity(&document, clean_format, &case.parse_options());

        let slice = Outcome::from_result(parse_slice(&document, clean_format, case.parse_options()));
        let streaming = Outcome::from_result(parse_streaming(&document, clean_format, case.parse_options(), case.parse_buffer));
        let push = Outcome::from_result(parse_push(&document, clean_format, case.parse_options(), case.chunk));

        assert_eq!(slice, streaming, "slice vs io disagree for row {row:?}");
        assert_eq!(slice, push, "slice vs push disagree for row {row:?}");
        assert_eq!(slice, Outcome::Parsed(case.expected_rows()), "round-trip lost data for row {row:?}");

        // When the row emits a BOM, also exercise the row's ReadBom policy
        // across every front end on the BOM-prefixed document.
        if case.write_bom_emit {
            let bom_document = emit_vec(&BENIGN, case.format, case.emit_options());
            let bom_slice = Outcome::from_result(parse_slice(&bom_document, case.format, case.parse_options()));
            let bom_streaming = Outcome::from_result(parse_streaming(&bom_document, case.format, case.parse_options(), case.parse_buffer));
            let bom_push = Outcome::from_result(parse_push(&bom_document, case.format, case.parse_options(), case.chunk));
            assert_eq!(bom_slice, bom_streaming, "BOM slice vs io disagree for row {row:?}");
            assert_eq!(bom_slice, bom_push, "BOM slice vs push disagree for row {row:?}");
            match row[READBOM] {
                0 => assert_eq!(
                    bom_slice,
                    Outcome::Parsed(case.expected_rows()),
                    "ReadBom::Detect must strip BOM for row {row:?}"
                ),
                1 => {
                    if let Outcome::Parsed(ref rows) = bom_slice
                        && !matches!(case.headers, HeadersKind::First)
                    {
                        assert!(
                            rows[0][0].starts_with(&[0xEF, 0xBB, 0xBF]),
                            "ReadBom::Preserve must keep BOM on first field for row {row:?}"
                        );
                    }
                }
                2 => assert_eq!(
                    bom_slice,
                    Outcome::Failed(ErrorKind::RejectedBom),
                    "ReadBom::Reject must reject BOM for row {row:?}"
                ),
                other => unreachable!("readbom value {other}"),
            }
        }
    }
}

/// Each invalid configuration and the documented reason its construction must
/// report. Every one asserts a rejected constructor, never a skipped case.
#[test]
fn invalid_configurations_are_rejected() {
    let base_parse = || ParseOptions::new().headers(Headers::None);

    // (format, reason substring). Byte-role collisions.
    let byte_role_cases: Vec<(FormatOptions, &str)> = vec![
        (FormatOptions::CSV.delimiter(b'"'), "delimiter and quote must be distinct"),
        (
            FormatOptions::CSV.delimiter(b'\n'),
            "record_ending must differ from delimiter and quote",
        ),
        (
            FormatOptions::CSV.escape(Escape::Backslash(b',')),
            "escape must differ from structural bytes",
        ),
        (
            FormatOptions::CSV.escape(Escape::Unquoted(b',')).quoting(Quoting::Never),
            "escape must differ from structural bytes",
        ),
        (
            FormatOptions::CSV.delimiter(b'\\').escape(Escape::Mysql).quoting(Quoting::Never),
            "MySQL escape byte must differ from structural bytes",
        ),
        (FormatOptions::CSV.comment(Some(b',')), "comment must differ from structural bytes"),
    ];

    // Incompatible policy pairs.
    let policy_cases: Vec<(FormatOptions, &str)> = vec![
        (
            FormatOptions::CSV.escape(Escape::Unquoted(b'\\')).quoting(Quoting::Always),
            "unquoted escaping requires Quoting::Never",
        ),
        (
            FormatOptions::CSV
                .syntax(Syntax::Compatible(Recovery::NONE))
                .quoting(Quoting::Always),
            "quote-producing output requires parser quote syntax",
        ),
        (
            FormatOptions::CSV.nulls(Nulls::PostgresCsv).quoting(Quoting::Never),
            "PostgreSQL CSV NULLs require protective quoting",
        ),
        (
            FormatOptions::CSV.nulls(Nulls::Mysql).quoting(Quoting::Never),
            "MySQL NULLs require quoting or unquoted escaping",
        ),
        (
            FormatOptions::PYTHON_ESCAPED.blank_records(BlankRecords::Skip),
            "skipping blank records requires a quoting policy that can write an empty field",
        ),
        (
            FormatOptions::POSTGRES_COPY_CSV.blank_records(BlankRecords::Skip),
            "skipping blank records drops a record holding one PostgreSQL CSV NULL",
        ),
    ];

    for (format, reason) in byte_role_cases.into_iter().chain(policy_cases) {
        assert_eq!(format.invalidity(), Some(reason), "invalidity oracle disagreed for {format:?}");
        let error = SliceReader::with_options(b"a,b\n", format, base_parse()).expect_err("invalid configuration must be rejected");
        assert_eq!(error.kind(), ErrorKind::Configuration, "for {format:?}");
        assert!(error.to_string().contains(reason), "error {error} did not mention {reason:?}");
        // The writer must reject the same configuration.
        let memory = GlobalPool::new();
        assert!(
            BytesWriter::with_options(format, EmitOptions::new(), &memory).is_err(),
            "writer accepted invalid {format:?}"
        );
    }

    // A zero buffer capacity is rejected at parser build, not by `invalidity`.
    assert!(FormatOptions::CSV.invalidity().is_none());
    let zero_buffer = SliceReader::with_options(
        b"a,b\n",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None).buffer_capacity(0),
    )
    .expect_err("zero buffer capacity must be rejected");
    assert_eq!(zero_buffer.kind(), ErrorKind::Configuration);
    assert!(zero_buffer.to_string().contains("buffer capacity must be greater than zero"));
}

#[cfg(feature = "multibyte")]
#[test]
fn invalid_multibyte_configurations_are_rejected() {
    let base_parse = || ParseOptions::new().headers(Headers::None);
    let cases: Vec<(FormatOptions, &str)> = vec![
        (
            FormatOptions::CSV.delimiter_sequence(b"abcde"),
            "a delimiter or record ending sequence must be 1 to 4 bytes",
        ),
        (
            FormatOptions::CSV.delimiter_sequence(b"a\"b"),
            "a delimiter or record ending sequence must not contain the quote or escape byte",
        ),
    ];
    for (format, reason) in cases {
        assert_eq!(format.invalidity(), Some(reason), "for {format:?}");
        let error =
            SliceReader::with_options(b"a,b\n", format, base_parse()).expect_err("invalid multibyte configuration must be rejected");
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert!(error.to_string().contains(reason), "error {error}");
    }
}

/// A record that exceeds a configured limit is rejected, not silently accepted.
#[test]
fn configured_limits_reject_oversized_input() {
    let format = FormatOptions::CSV;
    let options = ParseOptions::new().headers(Headers::None).limits(Limits::new(1024, 4, 16));
    let error = parse_slice(b"toolongfield,b\n", format, options).expect_err("field over the limit must be rejected");
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 4 });
}

fn static_dynamic_agree<F: coseva::format::StaticFormat>() {
    let format = <F as coseva::format::StaticFormat>::FORMAT;
    let document = emit_vec(&BENIGN, format, EmitOptions::new().headers(WriteHeaders::None));
    let options = || ParseOptions::new().headers(Headers::None);

    let mut static_parser = SliceReader::<F>::new(&document, options()).expect("static parser constructs");
    let mut static_rows = Rows::new();
    while let Some(mut line) = static_parser.next_line().expect("static next_line") {
        let record = line.record().expect("static record");
        static_rows.push(record.iter().map(<[u8]>::to_vec).collect());
    }

    let dynamic_rows = parse_slice(&document, format, options()).expect("dynamic parse");
    assert_eq!(
        static_rows, dynamic_rows,
        "static and dynamic parsers disagree for a built-in format"
    );
}

#[test]
fn static_and_dynamic_parsers_agree() {
    use coseva::format::{
        BackslashCsv, BackslashTsv, CommentedCsv, Csv, Excel, Mysql, Pipe, PostgresCopyCsv, PythonCsv, PythonEscaped, Rfc4180, Semicolon,
        TrimmedCsv, Tsv,
    };
    static_dynamic_agree::<Csv>();
    static_dynamic_agree::<Tsv>();
    static_dynamic_agree::<Semicolon>();
    static_dynamic_agree::<Pipe>();
    static_dynamic_agree::<BackslashCsv>();
    static_dynamic_agree::<BackslashTsv>();
    static_dynamic_agree::<CommentedCsv>();
    static_dynamic_agree::<TrimmedCsv>();
    static_dynamic_agree::<PythonCsv>();
    static_dynamic_agree::<PythonEscaped>();
    static_dynamic_agree::<Rfc4180>();
    static_dynamic_agree::<Excel>();
    static_dynamic_agree::<PostgresCopyCsv>();
    static_dynamic_agree::<Mysql>();
}

#[cfg(feature = "parallel")]
#[test]
fn parallel_parser_agrees_with_slice() {
    use coseva::parallel::ParallelParser;

    // A representative valid subset that the parallel splitter supports: it
    // requires double-quote escaping (policies 0..5), no comments, single-byte
    // separators, and enabled quoting, all of which these formats satisfy.
    for sep in 0..5usize {
        for policy in 0..5usize {
            let mut format = FormatOptions::CSV;
            format = apply_sep(format, sep);
            format = apply_policy(format, policy);
            let document = emit_vec(&BENIGN, format, EmitOptions::new().headers(WriteHeaders::None));

            let slice = parse_slice(&document, format, ParseOptions::new().headers(Headers::None)).expect("slice parse");
            let parallel = ParallelParser::builder_with_options(format, ParseOptions::new().headers(Headers::None))
                .build()
                .expect("valid parallel configuration")
                .byte_records(&document)
                .expect("parallel parse");
            let parallel_rows: Rows = parallel.iter().map(|record| record.iter().map(<[u8]>::to_vec).collect()).collect();
            assert_eq!(slice, parallel_rows, "parallel and slice disagree for sep {sep}, policy {policy}");
        }
    }
}
