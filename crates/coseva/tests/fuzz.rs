// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Property-based and coverage-guided tests driven by
//! [`bolero`](https://docs.rs/bolero/latest/bolero/).
//!
//! Each target runs as an ordinary, bounded test under `cargo test`, replaying
//! its tracked corpus and a capped number of generated inputs so the suite
//! stays fast.
//!
//! # Design: two configuration domains
//!
//! Generated configurations are split into a *valid* domain and an *invalid*
//! domain, because a single generator that mixes them cannot tell a parser bug
//! from a configuration rule it happened to trip over.
//!
//! * The valid domain ([`ValidDialect`]) assigns byte roles in a fixed order so
//!   the result is a configuration the crate always accepts. Its properties
//!   *fail* if construction is rejected, rather than silently dropping the
//!   case, so an agreement or round-trip property can never "pass" by having
//!   every front end reject the same format.
//! * The invalid configuration table builds a configuration that
//!   violates exactly one documented rule and asserts that specific rule fires.
//!   A rejected constructor is the asserted outcome, never a skipped case.
//!
//! [`valid_domain_reaches_every_public_variant`] is a deterministic
//! configuration smoke test over a curated subset of public parser option
//! variants — including [`Escape::Unquoted`], [`WriteBom::Emit`],
//! [`Headers::Provided`], field-count policies, non-default I/O buffer
//! capacities, and (under the `multibyte` feature) multi-byte separators —
//! checking parsed field values and cross-parser parity across every front
//! end. It does not exhaustively enumerate every parser or writer option
//! combination.
//!
//! # Corpus
//!
//! Coverage-increasing and regression inputs live under
//! `tests/__fuzz__/<target_name>/corpus/`, which bolero replays on every
//! `cargo test`. The raw-byte targets ([`raw_parsing_across_front_ends`],
//! [`parse_emit_round_trip`], and [`filter_matches_manual_scan`]) take their
//! corpus files as literal input bytes, so a discovered failure is committed
//! there verbatim as a permanent regression.

use std::io::Cursor;
use std::num::NonZeroUsize;

use bolero::TypeGenerator;
use bytesbuf::mem::GlobalPool;
use coseva::config::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Limits, Nulls, ParseOptions, Quoting, ReadBom,
    RecordEnding, Recovery, Syntax, Whitespace, WriteBom, WriteHeaders,
};
#[cfg(feature = "parallel")]
use coseva::parallel::ParallelParser;
use coseva::stream::adapters::{BytesWriter, IoReader, IoWriter, SliceReader};
use coseva::stream::{ByteReader, RecordWriter};
use coseva::{ByteRecord, Error, ErrorKind, Location, Predicate};
mod common;

use common::{FrontEnd, ReadPath, parse_snapshots};

/// Records reduced to plain bytes, so results from different parsers compare.
type Rows = Vec<Vec<Vec<u8>>>;

/// Iterations each bounded `cargo test` run performs on top of the corpus.
///
/// Small on purpose: ordinary test runs stay fast while the corpus still
/// replays in full. The campaign builds with `--cfg fuzzing`, where these
/// calls are no-ops, so a real campaign is never capped by them.
const BOUNDED_ITERATIONS: usize = 4096;

/// Bytes the generators draw structural characters from.
///
/// Restricting the alphabet keeps generated inputs dense in the characters that
/// drive parser state transitions rather than in inert payload bytes.
const STRUCTURAL: &[u8] = b",;\t|\"'\\\r\n#\0 ";

/// A parse outcome reduced to what every parser must agree on.
///
/// Errors compare by raw [`ErrorKind`]: every front end now refuses a rejected
/// BOM with the same [`ErrorKind::RejectedBom`], so no class normalization is
/// needed and a genuine cross-front-end disagreement is never masked.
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

/// Collect every record a slice parser yields.
fn parse_slice(input: &[u8], format: FormatOptions, options: ParseOptions) -> Result<Rows, Error> {
    common::parse_rows(input, format, options, common::FrontEnd::Slice, common::ReadPath::Borrowed)
}

/// Collect every record a streaming parser yields, over a chosen buffer size.
fn parse_streaming(input: &[u8], format: FormatOptions, options: ParseOptions) -> Result<Rows, Error> {
    common::parse_rows(input, format, options, common::FrontEnd::IoConfigured, common::ReadPath::Borrowed)
}

/// Collect every record a push parser yields when lent fixed-size chunks.
fn parse_push(input: &[u8], format: FormatOptions, options: ParseOptions, chunk: usize) -> Result<Rows, Error> {
    common::parse_rows(
        input,
        format,
        options,
        common::FrontEnd::Push(chunk.max(1)),
        common::ReadPath::Bytes,
    )
}

/// A generated CSV dialect drawn from the *valid* domain.
///
/// The fields are raw bytes rather than the crate's enums so that the fuzzer
/// mutates a flat byte string. Each is folded into range and byte roles are
/// assigned in a fixed order that skips collisions, so [`Self::format`] always
/// yields a configuration the crate accepts. The properties over this type
/// assert exactly that, rather than tolerating a rejection.
#[derive(Debug, Clone, Copy, TypeGenerator)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is an independent generator knob, not a state flag"
)]
struct ValidDialect {
    delimiter: u8,
    quote: u8,
    record_ending: u8,
    escape: u8,
    escape_byte: u8,
    comment: u8,
    trim: u8,
    blank_records: u8,
    syntax: u8,
    recovery: u8,
    nulls: u8,
    quoting: u8,
    read_bom: u8,
    write_bom: bool,
    skip_initial_space: bool,
    headers: u8,
    provided_headers: bool,
    field_count: u8,
    emit_field_count: u8,
    parse_buffer: u8,
    emit_buffer: u8,
    multibyte_delimiter: bool,
    max_record_bytes: u16,
    max_field_bytes: u16,
    max_fields: u8,
}

impl ValidDialect {
    /// The delimiter this dialect resolves to.
    ///
    /// Use the same byte assignment for rendering and parsing.
    fn delimiter(self) -> u8 {
        self.byte_roles().0
    }

    /// Assign every structural byte role so no two collide.
    ///
    /// CR and LF are reserved up front, so a `Newline` or `CrLf` record ending
    /// never lands on the delimiter, quote, escape or comment. Roles are then
    /// chosen in a fixed order, each avoiding the ones already taken, so the
    /// result always satisfies [`FormatOptions::invalidity`].
    fn byte_roles(self) -> (u8, u8, RecordEnding, Escape, Option<u8>) {
        let mut taken = vec![b'\r', b'\n'];
        if self.escape % 4 == 2 {
            taken.extend_from_slice(b"0bnrtZ");
        }
        let mysql_nulls = self.nulls % 3 == 2;
        if mysql_nulls {
            taken.extend_from_slice(b"\\N");
        }
        let delimiter = pick_into(&mut taken, self.delimiter);
        let quote = pick_into(&mut taken, self.quote);
        let ending = match self.record_ending % 3 {
            0 => RecordEnding::Newline,
            1 => RecordEnding::CrLf,
            _ => RecordEnding::Byte(pick_into(&mut taken, self.record_ending)),
        };
        if mysql_nulls {
            taken.retain(|&byte| byte != b'\\');
        }
        let escape = match self.escape % 4 {
            1 => Escape::Backslash(pick_into(&mut taken, self.escape_byte)),
            2 if !taken.contains(&b'\\') => {
                taken.push(b'\\');
                Escape::Mysql
            }
            3 => Escape::Unquoted(pick_into(&mut taken, self.escape_byte)),
            _ => Escape::DoubleQuote,
        };
        if mysql_nulls {
            taken.push(b'\\');
        }
        let comment = if self.comment.is_multiple_of(4) {
            None
        } else {
            Some(pick_into(&mut taken, self.comment))
        };
        (delimiter, quote, ending, escape, comment)
    }

    /// The quoting policy this dialect resolves to.
    ///
    /// An unquoted escape forces [`Quoting::Never`], the only policy compatible
    /// with it; every other case is free to vary. Quote syntax is always on
    /// (see [`Self::syntax_policy`]), so quote-producing policies stay valid.
    fn quoting_policy(self, escape: Escape) -> Quoting {
        if escape_escapes_unquoted(escape) {
            return Quoting::Never;
        }
        match self.quoting % 5 {
            0 => Quoting::Necessary,
            1 => Quoting::Always,
            2 => Quoting::Never,
            3 => Quoting::NonNumeric,
            _ => Quoting::Raw,
        }
    }

    /// The null-encoding policy, held to values compatible with the rest.
    fn nulls_policy(self, escape: Escape, quoting: Quoting) -> Nulls {
        let escapes_unquoted = escape_escapes_unquoted(escape);
        let protective = matches!(quoting, Quoting::Necessary | Quoting::Always | Quoting::NonNumeric);
        match self.nulls % 3 {
            1 if protective && !escapes_unquoted => Nulls::PostgresCsv,
            2 if protective || escapes_unquoted => Nulls::Mysql,
            _ => Nulls::None,
        }
    }

    /// Pick a structural byte, avoiding collisions with already-chosen roles.
    fn pick(seed: u8, taken: &[u8]) -> u8 {
        let start = usize::from(seed) % STRUCTURAL.len();
        for offset in 0..STRUCTURAL.len() {
            let candidate = STRUCTURAL[(start + offset) % STRUCTURAL.len()];
            if !taken.contains(&candidate) {
                return candidate;
            }
        }
        b','
    }

    /// Realize the format half of the dialect.
    fn format(self) -> FormatOptions {
        let (delimiter, quote, ending, escape, comment) = self.byte_roles();
        let trim = match self.trim % 5 {
            0 => Whitespace::NONE,
            1 => Whitespace::FIELDS,
            2 => Whitespace::HEADERS,
            3 => Whitespace::ALL,
            _ => Whitespace::ALL.unquoted_only(),
        };
        let syntax = self.syntax_policy();
        let quoting = self.quoting_policy(escape);
        let nulls = self.nulls_policy(escape, quoting);
        // Skipping blank records needs a writer that can tell a lone empty
        // field (or PostgreSQL CSV NULL) from a blank record.
        let can_skip = quoting != Quoting::Never && nulls != Nulls::PostgresCsv;

        let format = FormatOptions::new()
            .delimiter(delimiter)
            .quote(quote)
            .record_ending(ending)
            .escape(escape)
            .comment(comment)
            .trim(trim)
            .blank_records(if self.blank_records.is_multiple_of(2) || !can_skip {
                BlankRecords::Preserve
            } else {
                BlankRecords::Skip
            })
            .syntax(syntax)
            .nulls(nulls)
            .quoting(quoting)
            .read_bom(match self.read_bom % 3 {
                0 => ReadBom::Detect,
                1 => ReadBom::Preserve,
                _ => ReadBom::Reject,
            })
            .write_bom(if self.write_bom { WriteBom::Emit } else { WriteBom::Omit })
            .initial_space(
                if self.skip_initial_space
                    && delimiter != b' '
                    && quote != b' '
                    && !matches!(ending, RecordEnding::Byte(b' '))
                    && !matches!(escape, Escape::Unquoted(b' '))
                {
                    InitialSpace::Skip
                } else {
                    InitialSpace::Preserve
                },
            );

        self.apply_multibyte(format, delimiter, quote, escape)
    }

    /// Layer a multi-byte delimiter on, keeping its tail off the quote/escape.
    #[cfg(feature = "multibyte")]
    fn apply_multibyte(self, format: FormatOptions, delimiter: u8, quote: u8, escape: Escape) -> FormatOptions {
        if !self.multibyte_delimiter {
            return format;
        }
        // Only the tail byte is constrained, and only against the quote and the
        // escape's own byte; it may otherwise repeat the lead delimiter.
        let escape_byte = match escape {
            Escape::DoubleQuote => quote,
            Escape::Backslash(byte) | Escape::Unquoted(byte) => byte,
            Escape::Mysql => b'\\',
        };
        let filler = Self::pick(self.escape_byte.wrapping_add(1), &[quote, escape_byte]);
        format.delimiter_sequence(&[delimiter, filler])
    }

    /// Without the feature there is nothing to layer.
    #[cfg(not(feature = "multibyte"))]
    #[expect(clippy::unused_self, reason = "mirrors the multibyte-enabled signature")]
    fn apply_multibyte(self, format: FormatOptions, _delimiter: u8, _quote: u8, _escape: Escape) -> FormatOptions {
        format
    }

    /// Realize the strictness policy, exercising each recovery flag.
    ///
    /// Quoting stays enabled so any quoting policy remains compatible; the
    /// three other flags vary freely.
    fn syntax_policy(self) -> Syntax {
        if self.syntax.is_multiple_of(2) {
            return Syntax::Strict;
        }
        Syntax::Compatible(
            Recovery::NONE
                .union(Recovery::QUOTING)
                .union(if self.recovery & 2 != 0 {
                    Recovery::UNQUOTED_QUOTES
                } else {
                    Recovery::NONE
                })
                .union(if self.recovery & 4 != 0 {
                    Recovery::ANY_BACKSLASH_ESCAPE
                } else {
                    Recovery::NONE
                })
                .union(if self.recovery & 8 != 0 {
                    Recovery::TRAILING_WHITESPACE_AFTER_QUOTE
                } else {
                    Recovery::NONE
                }),
        )
    }

    /// Headers policy, including the caller-provided variant.
    fn headers(self) -> Headers {
        match self.headers % 3 {
            0 => Headers::None,
            1 => Headers::FirstRecord,
            _ if self.provided_headers => Headers::Provided(ByteRecord::from_iter([b"h0".as_slice(), b"h1"])),
            _ => Headers::FirstRecord,
        }
    }

    /// Realize the parse half of the dialect.
    fn parse(self) -> ParseOptions {
        ParseOptions::new()
            .headers(self.headers())
            .field_count(field_count(self.field_count))
            .buffer_capacity(buffer_capacity(self.parse_buffer).get())
            .limits(self.limits())
    }

    /// Realize emitter options, covering every field-count policy and capacity.
    fn emit(self) -> EmitOptions {
        let chunk_size = buffer_capacity(self.emit_buffer);
        EmitOptions::new()
            .field_count(field_count(self.emit_field_count))
            .output_chunk_size(chunk_size)
            .headers(if self.write_bom { WriteHeaders::Auto } else { WriteHeaders::None })
    }

    /// A format that preserves field bytes exactly, for round-tripping.
    ///
    /// Uses the same collision-free byte roles as [`Self::format`] but pins the
    /// escape to `DoubleQuote` and forces `Quoting::Always`, so every field —
    /// including ones holding the delimiter, quote or a record ending — is
    /// written quoted and read back byte-for-byte.
    fn round_trip_format(self) -> FormatOptions {
        let (delimiter, quote, ending, _escape, _comment) = self.byte_roles();
        FormatOptions::new()
            .delimiter(delimiter)
            .quote(quote)
            .record_ending(ending)
            .escape(Escape::DoubleQuote)
            .comment(None)
            .trim(Whitespace::NONE)
            .blank_records(BlankRecords::Preserve)
            .syntax(Syntax::Strict)
            .nulls(Nulls::None)
            .quoting(Quoting::Always)
            .read_bom(ReadBom::Preserve)
            .write_bom(WriteBom::Omit)
            .initial_space(InitialSpace::Preserve)
    }

    /// Resource limits kept small enough to actually bind.
    fn limits(self) -> Limits {
        Limits::new(
            usize::from(self.max_record_bytes % 512) + 1,
            usize::from(self.max_field_bytes % 256) + 1,
            usize::from(self.max_fields % 16) + 1,
        )
    }

    /// Parse options whose limits never bind, for cross-front-end agreement.
    fn parse_unbounded(self) -> ParseOptions {
        self.parse().limits(Limits::new(1 << 20, 1 << 20, 1 << 10))
    }

    /// Render generated content as a document in this dialect's delimiter.
    fn render(self, input: &Input) -> Vec<u8> {
        input.render(self.delimiter())
    }
}

/// Map a byte to a field-count policy, covering all three variants.
fn field_count(seed: u8) -> FieldCount {
    match seed % 3 {
        0 => FieldCount::Flexible,
        1 => FieldCount::MatchFirst,
        _ => FieldCount::Exact(usize::from(seed % 8) + 1),
    }
}

/// Map a byte to a non-zero buffer capacity, half the time a non-default value.
fn buffer_capacity(seed: u8) -> NonZeroUsize {
    let raw = if seed.is_multiple_of(2) { 8 * 1024 } else { usize::from(seed) + 1 };
    NonZeroUsize::new(raw).expect("buffer capacity is non-zero")
}

/// Pick a structural byte with [`ValidDialect::pick`], then reserve it.
fn pick_into(taken: &mut Vec<u8>, seed: u8) -> u8 {
    let byte = ValidDialect::pick(seed, taken);
    taken.push(byte);
    byte
}

/// Whether an escape applies outside quoted fields.
fn escape_escapes_unquoted(escape: Escape) -> bool {
    matches!(escape, Escape::Mysql | Escape::Unquoted(_))
}

/// Generated CSV input.
///
/// A raw byte string alone rarely forms a well-shaped record, so inputs are
/// generated as a structure and rendered. The rendered text still contains
/// quotes, delimiters and newlines drawn from the structural alphabet, so it
/// reaches the same states raw bytes would, but far more often.
#[derive(Debug, Clone, TypeGenerator)]
struct Input {
    /// Rendered directly, letting the fuzzer reach states the shaped form cannot.
    raw: Vec<u8>,
    /// Rendered as delimiter-joined, newline-separated fields.
    shaped: Vec<Vec<Vec<u8>>>,
    use_raw: bool,
}

impl Input {
    fn render(&self, delimiter: u8) -> Vec<u8> {
        if self.use_raw {
            return self.raw.clone();
        }
        let mut out = Vec::new();
        for row in &self.shaped {
            for (index, field) in row.iter().enumerate() {
                if index > 0 {
                    out.push(delimiter);
                }
                out.extend_from_slice(field);
            }
            out.push(b'\n');
        }
        out
    }
}

/// Cap an ordinary `cargo test` run so the whole suite stays fast; a no-op
/// under the coverage-guided campaign, which sets its own budget.
///
/// A macro rather than a function so it applies to both the
/// [`TypeGenerator`](https://docs.rs/bolero/latest/bolero/trait.TypeGenerator.html)
/// targets and the raw `&[u8]` targets, whose generator and engine types
/// differ and which no single generic signature covers cleanly.
macro_rules! bounded {
    () => {
        bolero::check!().with_iterations(BOUNDED_ITERATIONS)
    };
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn valid_configurations_always_construct() {
    bounded!().with_type::<ValidDialect>().for_each(|dialect| {
        let format = dialect.format();
        assert!(
            format.invalidity().is_none(),
            "valid domain produced a rejected format: {:?} ({:?})",
            format.invalidity(),
            format,
        );
        // Every front end must accept it, since the domain is valid.
        let memory = GlobalPool::new();
        SliceReader::with_options(b"", format, dialect.parse()).expect("slice reader rejected a valid configuration");
        IoReader::with_options(Cursor::new(b""), format, dialect.parse()).expect("io reader rejected a valid configuration");
        ByteReader::with_options(format, dialect.parse()).expect("byte reader rejected a valid configuration");
        let _ = BytesWriter::with_options(format, dialect.emit(), &memory).expect("bytes writer rejected a valid configuration");
    });
}

fn outcomes_agree_under_limits(left: &Outcome, right: &Outcome) -> bool {
    left == right
        || matches!(
            (left, right),
            (
                Outcome::Failed(ErrorKind::FieldTooLarge { .. } | ErrorKind::RecordTooLarge { .. }),
                Outcome::Failed(ErrorKind::FieldTooLarge { .. } | ErrorKind::RecordTooLarge { .. }),
            )
        )
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn all_parsers_agree_under_limits() {
    bounded!().with_type::<(ValidDialect, Input)>().for_each(|(dialect, input)| {
        let format = dialect.format();
        let options = dialect.parse();
        let bytes = dialect.render(input);

        let slice = Outcome::from_result(parse_slice(&bytes, format, options.clone()));
        let streaming = Outcome::from_result(parse_streaming(&bytes, format, options.clone()));
        let push = Outcome::from_result(parse_push(&bytes, format, options, bytes.len().max(1)));

        assert!(
            outcomes_agree_under_limits(&slice, &streaming),
            "slice and streaming parsers disagreed under limits on {bytes:?}: {slice:?} vs {streaming:?}"
        );
        assert!(
            outcomes_agree_under_limits(&slice, &push),
            "slice and push parsers disagreed under limits on {bytes:?}: {slice:?} vs {push:?}"
        );
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn push_parser_agrees_under_limits_regardless_of_chunking() {
    bounded!()
        .with_type::<(ValidDialect, Input, u8)>()
        .for_each(|(dialect, input, chunk)| {
            let format = dialect.format();
            let options = dialect.parse();
            let bytes = dialect.render(input);

            let whole = Outcome::from_result(parse_push(&bytes, format, options.clone(), bytes.len().max(1)));
            let split = Outcome::from_result(parse_push(&bytes, format, options, usize::from(*chunk).max(1)));

            assert!(
                outcomes_agree_under_limits(&whole, &split),
                "push parser depended on chunk boundaries under limits for {bytes:?}: {whole:?} vs {split:?}"
            );
        });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn all_parsers_agree() {
    bounded!().with_type::<(ValidDialect, Input)>().for_each(|(dialect, input)| {
        let format = dialect.format();
        let options = dialect.parse_unbounded();
        let bytes = dialect.render(input);

        let slice = Outcome::from_result(parse_slice(&bytes, format, options.clone()));
        let streaming = Outcome::from_result(parse_streaming(&bytes, format, options));

        assert_eq!(slice, streaming, "slice and streaming parsers disagreed on {bytes:?}");
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn push_parser_agrees_regardless_of_chunking() {
    bounded!()
        .with_type::<(ValidDialect, Input, u8)>()
        .for_each(|(dialect, input, chunk)| {
            let format = dialect.format();
            let options = dialect.parse_unbounded();
            let bytes = dialect.render(input);

            let whole = Outcome::from_result(parse_push(&bytes, format, options.clone(), bytes.len().max(1)));
            let split = Outcome::from_result(parse_push(&bytes, format, options, usize::from(*chunk).max(1)));

            assert_eq!(whole, split, "push parser depended on chunk boundaries for {bytes:?}");
        });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn push_parser_agrees_with_slice_parser() {
    bounded!().with_type::<(ValidDialect, Input)>().for_each(|(dialect, input)| {
        let format = dialect.format();
        let options = dialect.parse_unbounded();
        let bytes = dialect.render(input);

        let slice = Outcome::from_result(parse_slice(&bytes, format, options.clone()));
        let push = Outcome::from_result(parse_push(&bytes, format, options, bytes.len().max(1)));

        assert_eq!(slice, push, "slice and push parsers disagreed on {bytes:?}");
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn encoding_round_trips_through_parsing() {
    bounded!()
        .with_type::<(ValidDialect, Vec<Vec<Vec<u8>>>)>()
        .for_each(|(dialect, rows)| {
            let format = dialect.round_trip_format();
            // Test-harness filter: skip empty row sets or zero-field rows
            // (a zero-field record writes an empty physical line that cannot
            // be distinguished from a single empty field on re-parse). Mixed
            // non-zero row widths are allowed and round-tripped under
            // `FieldCount::Flexible`.
            if rows.is_empty() || rows.iter().any(Vec::is_empty) {
                return;
            }

            // Construction cannot fail here: `round_trip_format` is valid by
            // design, so a failure is a bug, not a case to skip.
            let memory = GlobalPool::new();
            let mut emitter = BytesWriter::with_options(
                format,
                EmitOptions::new().headers(WriteHeaders::None).field_count(FieldCount::Flexible),
                &memory,
            )
            .expect("round-trip format must construct a writer");
            for row in rows {
                emitter.push(row.iter()).expect("encode a record");
            }
            let reencoded = emitter.finish_vec().expect("finish writer");

            let parsed = parse_slice(
                &reencoded,
                format,
                ParseOptions::new()
                    .headers(Headers::None)
                    .field_count(FieldCount::Flexible)
                    .limits(Limits::new(1 << 20, 1 << 20, 1 << 10)),
            );

            assert_eq!(
                parsed.as_deref().ok(),
                Some(rows.as_slice()),
                "round trip lost data for {rows:?} encoded as {reencoded:?}"
            );
        });
}

/// Every named preset, and whether it writes a NULL distinctly from an empty
/// field. A preset that does not reads a NULL back as an empty field.
const PRESETS: [(FormatOptions, bool); 14] = [
    (FormatOptions::CSV, false),
    (FormatOptions::TSV, false),
    (FormatOptions::SEMICOLON, false),
    (FormatOptions::PIPE, false),
    (FormatOptions::BACKSLASH_CSV, false),
    (FormatOptions::BACKSLASH_TSV, false),
    (FormatOptions::COMMENTED_CSV, false),
    (FormatOptions::TRIMMED_CSV, false),
    (FormatOptions::PYTHON_CSV, false),
    (FormatOptions::PYTHON_ESCAPED, false),
    (FormatOptions::RFC4180, false),
    (FormatOptions::EXCEL, false),
    (FormatOptions::POSTGRES_COPY_CSV, true),
    (FormatOptions::MYSQL, true),
];

/// Byte strings that each mean something to at least one preset: edge
/// whitespace a trim or `skip_initial_space` strips, record terminators,
/// delimiters, quotes, escapes, comment markers, a byte-order mark, and NULL
/// spellings.
const HOSTILE_PIECES: [&[u8]; 20] = [
    b" ",
    b"\t",
    b"\r",
    b"\n",
    b"\r\n",
    b",",
    b";",
    b"|",
    b"\"",
    b"'",
    b"\\",
    b"\\N",
    b"N",
    b"#",
    b"\xEF\xBB\xBF",
    b"\x0c",
    b"\x0b",
    b"\0",
    b"a",
    b"NULL",
];

/// A field built from [`HOSTILE_PIECES`], or a NULL.
#[derive(Debug, Clone, TypeGenerator)]
struct HostileField {
    null: bool,
    pieces: Vec<u8>,
}

impl HostileField {
    fn value(&self) -> Option<Vec<u8>> {
        (!self.null).then(|| {
            self.pieces
                .iter()
                .flat_map(|piece| HOSTILE_PIECES[usize::from(*piece) % HOSTILE_PIECES.len()])
                .copied()
                .collect()
        })
    }
}

/// Records whose fields may be NULL.
type NullableRows = Vec<Vec<Option<Vec<u8>>>>;

/// Collect every record, reporting a NULL field as `None`.
fn parse_nullable(input: &[u8], format: FormatOptions) -> Result<NullableRows, Error> {
    let options = ParseOptions::new()
        .headers(Headers::None)
        .limits(Limits::new(1 << 20, 1 << 20, 1 << 10));
    let mut parser = SliceReader::with_options(input, format, options)?;
    let mut rows = NullableRows::new();
    while let Some(mut line) = parser.next_line()? {
        let record = line.record()?;
        rows.push(
            (0..record.len())
                .map(|index| match record.is_null(index) {
                    Some(true) => None,
                    _ => record.get(index).map(<[u8]>::to_vec),
                })
                .collect(),
        );
    }
    Ok(rows)
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn every_preset_reads_back_what_it_writes() {
    bounded!()
        .with_type::<(u8, Vec<Vec<HostileField>>)>()
        .for_each(|(preset, records)| {
            let (format, keeps_nulls) = PRESETS[usize::from(*preset) % PRESETS.len()];
            // A record with no fields has no written form to read back.
            let rows: NullableRows = records
                .iter()
                .filter(|record| !record.is_empty())
                .map(|record| record.iter().map(HostileField::value).collect())
                .collect();

            let memory = GlobalPool::new();
            let mut emitter = BytesWriter::with_options(format, EmitOptions::new().headers(WriteHeaders::None), &memory)
                .expect("a preset must construct a writer");
            for row in &rows {
                let outcome = emitter
                    .push_nullable(row.iter().map(Option::as_deref))
                    .map_err(|error| error.to_string());
                assert_eq!(outcome, Ok(()), "{format:?} refused {row:?}");
            }
            let written = emitter.finish_vec().expect("finish writer");

            let expected: NullableRows = if keeps_nulls {
                rows
            } else {
                rows.into_iter()
                    .map(|row| row.into_iter().map(|field| Some(field.unwrap_or_default())).collect())
                    .collect()
            };
            assert_eq!(
                parse_nullable(&written, format).ok(),
                Some(expected),
                "{format:?} did not read back {written:?}",
            );
        });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn limits_are_never_exceeded() {
    bounded!().with_type::<(ValidDialect, Input)>().for_each(|(dialect, input)| {
        let format = dialect.format();
        let limits = dialect.limits();
        let bytes = dialect.render(input);

        let Ok(rows) = parse_slice(&bytes, format, dialect.parse()) else {
            return;
        };
        for row in &rows {
            assert!(row.len() <= limits.max_fields, "record exceeded the field limit");
            for field in row {
                assert!(field.len() <= limits.max_field_bytes, "field exceeded the byte limit");
            }
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn record_accessors_are_self_consistent() {
    bounded!().with_type::<(ValidDialect, Input)>().for_each(|(dialect, input)| {
        let format = dialect.format();
        let bytes = dialect.render(input);
        let Ok(mut parser) = SliceReader::with_options(&bytes, format, dialect.parse()) else {
            return;
        };

        while let Ok(Some(mut line)) = parser.next_line() {
            let Ok(record) = line.record() else { return };
            let collected: Vec<_> = record.iter().collect();

            assert_eq!(record.len(), collected.len(), "len disagreed with iter");
            assert_eq!(record.is_empty(), collected.is_empty());
            assert_eq!(record.get(record.len()), None, "read past the last field");

            for (index, field) in collected.iter().enumerate() {
                assert_eq!(record.get(index), Some(*field), "get disagreed with iter");
                match record.get_str(index) {
                    Ok(Some(text)) => assert_eq!(text.as_bytes(), *field),
                    Ok(None) => assert!(record.is_null(index).unwrap_or(false)),
                    Err(_) => drop(std::str::from_utf8(field).expect_err("non-UTF-8 field")),
                }
            }
        }
    });
}

/// One built invalid configuration and the exact reason it must be rejected.
struct InvalidCase {
    label: &'static str,
    format: FormatOptions,
    reason: &'static str,
    parse: ParseOptions,
}

/// The reason string of the one non-format (buffer-capacity) invalid rule.
const BUFFER_CAPACITY_REASON: &str = "buffer capacity must be greater than zero";

/// Build every invalid configuration case.
///
/// Each entry violates a single rule from [`FormatOptions::invalidity`] (or
/// the buffer-capacity check), so the assertion can name the exact
/// incompatibility rather than accepting any error.
fn invalid_cases() -> Vec<InvalidCase> {
    let base = FormatOptions::CSV;
    let headerless = || ParseOptions::new().headers(Headers::None);
    let cases = vec![
        InvalidCase {
            label: "delimiter equals quote",
            format: base.delimiter(b'"'),
            reason: "delimiter and quote must be distinct",
            parse: headerless(),
        },
        InvalidCase {
            label: "record ending equals delimiter",
            format: base.record_ending(RecordEnding::Byte(b',')),
            reason: "record_ending must differ from delimiter and quote",
            parse: headerless(),
        },
        InvalidCase {
            label: "backslash escape equals delimiter",
            format: base.escape(Escape::Backslash(b',')),
            reason: "escape must differ from structural bytes",
            parse: headerless(),
        },
        InvalidCase {
            label: "mysql escape equals delimiter",
            format: base.delimiter(b'\\').escape(Escape::Mysql),
            reason: "MySQL escape byte must differ from structural bytes",
            parse: headerless(),
        },
        InvalidCase {
            label: "unquoted escape equals delimiter",
            format: base.escape(Escape::Unquoted(b',')).quoting(Quoting::Never),
            reason: "escape must differ from structural bytes",
            parse: headerless(),
        },
        InvalidCase {
            label: "comment equals delimiter",
            format: base.comment(Some(b',')),
            reason: "comment must differ from structural bytes",
            parse: headerless(),
        },
        InvalidCase {
            label: "unquoted escape with quoting enabled",
            format: base.escape(Escape::Unquoted(b'\\')).quoting(Quoting::Necessary),
            reason: "unquoted escaping requires Quoting::Never",
            parse: headerless(),
        },
        InvalidCase {
            label: "quote-producing output without quote syntax",
            format: base.syntax(Syntax::Compatible(Recovery::NONE)).quoting(Quoting::Always),
            reason: "quote-producing output requires parser quote syntax",
            parse: headerless(),
        },
        InvalidCase {
            label: "postgres csv nulls without quoting",
            format: base.nulls(Nulls::PostgresCsv).quoting(Quoting::Never),
            reason: "PostgreSQL CSV NULLs require protective quoting",
            parse: headerless(),
        },
        InvalidCase {
            label: "zero parse buffer capacity",
            format: base,
            reason: BUFFER_CAPACITY_REASON,
            parse: ParseOptions::new().headers(Headers::None).buffer_capacity(0),
        },
        InvalidCase {
            label: "skip blank records without quoting",
            format: base.blank_records(BlankRecords::Skip).quoting(Quoting::Never),
            reason: "skipping blank records requires a quoting policy that can write an empty field",
            parse: headerless(),
        },
        InvalidCase {
            label: "skip blank records with postgres csv nulls",
            format: base.blank_records(BlankRecords::Skip).nulls(Nulls::PostgresCsv),
            reason: "skipping blank records drops a record holding one PostgreSQL CSV NULL",
            parse: headerless(),
        },
    ];
    #[cfg(feature = "multibyte")]
    let cases = {
        let mut cases = cases;
        cases.push(InvalidCase {
            label: "multibyte delimiter longer than four bytes",
            format: base.delimiter_sequence(b",abcd"),
            reason: "a delimiter or record ending sequence must be 1 to 4 bytes",
            parse: headerless(),
        });
        cases.push(InvalidCase {
            label: "multibyte delimiter containing quote byte",
            format: base.delimiter_sequence(b",\""),
            reason: "a delimiter or record ending sequence must not contain the quote or escape byte",
            parse: headerless(),
        });
        cases
    };
    cases
}

#[test]
fn invalid_configurations_assert_their_specific_rule() {
    for case in invalid_cases() {
        // The format-level rules are reported by `invalidity` verbatim; the
        // buffer-capacity rule surfaces only when a parser is built.
        if case.reason != BUFFER_CAPACITY_REASON {
            assert_eq!(
                case.format.invalidity(),
                Some(case.reason),
                "{} did not report its documented reason",
                case.label,
            );
        }

        // Constructing any front end must fail with `Configuration`, and never
        // yield a usable parser that a property could count as a parse.
        let error = SliceReader::with_options(b"a,b\n", case.format, case.parse.clone()).expect_err(case.label);
        assert_eq!(
            error.kind(),
            ErrorKind::Configuration,
            "{} was not a configuration error",
            case.label,
        );
        assert!(
            error.to_string().contains(case.reason),
            "{} error {error:?} did not mention {:?}",
            case.label,
            case.reason,
        );

        // The emitter path rejects the same formats (except the read-only
        // buffer rule, which the emitter's own capacity governs instead).
        if case.reason != BUFFER_CAPACITY_REASON {
            let memory = GlobalPool::new();
            assert!(
                BytesWriter::with_options(case.format, EmitOptions::new(), &memory).is_err(),
                "{} was accepted by the writer",
                case.label,
            );
        }
    }
}

/// A named valid configuration and the variant tags it is responsible for.
struct VariantCase {
    tags: &'static [&'static str],
    format: FormatOptions,
    parse: ParseOptions,
}

/// Simple benign records every dialect parses identically: no structural
/// bytes, no empty fields, so trimming, nulls, comments and blank-record
/// handling cannot change the result.
const BENIGN: [[&[u8]; 2]; 2] = [[b"alpha", b"bravo"], [b"charlie", b"delta"]];

/// Render [`BENIGN`] with explicit separators.
fn benign_document(delimiter: &[u8], ending: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for row in BENIGN {
        for (index, field) in row.iter().enumerate() {
            if index > 0 {
                out.extend_from_slice(delimiter);
            }
            out.extend_from_slice(field);
        }
        out.extend_from_slice(ending);
    }
    out
}

/// Every valid parser-side variant, each on an otherwise-default CSV base.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per public variant; a table is clearer than splitting it"
)]
fn variant_cases() -> Vec<VariantCase> {
    let base = FormatOptions::CSV;
    let headerless = || ParseOptions::new().headers(Headers::None);
    let cases = vec![
        VariantCase {
            tags: &["escape.doublequote"],
            format: base,
            parse: headerless(),
        },
        VariantCase {
            tags: &["escape.backslash"],
            format: base.escape(Escape::Backslash(b'\\')),
            parse: headerless(),
        },
        VariantCase {
            tags: &["escape.mysql"],
            format: base.escape(Escape::Mysql).quoting(Quoting::Never),
            parse: headerless(),
        },
        VariantCase {
            tags: &["escape.unquoted"],
            format: base.escape(Escape::Unquoted(b'\\')).quoting(Quoting::Never),
            parse: headerless(),
        },
        VariantCase {
            tags: &["ending.newline"],
            format: base.record_ending(RecordEnding::Newline),
            parse: headerless(),
        },
        VariantCase {
            tags: &["ending.crlf"],
            format: base.record_ending(RecordEnding::CrLf),
            parse: headerless(),
        },
        VariantCase {
            tags: &["ending.byte"],
            format: base.record_ending(RecordEnding::Byte(b'|')),
            parse: headerless(),
        },
        VariantCase {
            tags: &["quoting.necessary"],
            format: base.quoting(Quoting::Necessary),
            parse: headerless(),
        },
        VariantCase {
            tags: &["quoting.always"],
            format: base.quoting(Quoting::Always),
            parse: headerless(),
        },
        VariantCase {
            tags: &["quoting.never"],
            format: base.quoting(Quoting::Never),
            parse: headerless(),
        },
        VariantCase {
            tags: &["quoting.nonnumeric"],
            format: base.quoting(Quoting::NonNumeric),
            parse: headerless(),
        },
        VariantCase {
            tags: &["quoting.raw"],
            format: base.quoting(Quoting::Raw),
            parse: headerless(),
        },
        VariantCase {
            tags: &["nulls.none"],
            format: base.nulls(Nulls::None),
            parse: headerless(),
        },
        VariantCase {
            tags: &["nulls.postgres"],
            format: base.nulls(Nulls::PostgresCsv).quoting(Quoting::Necessary),
            parse: headerless(),
        },
        VariantCase {
            tags: &["nulls.mysql"],
            format: base.escape(Escape::Mysql).quoting(Quoting::Never).nulls(Nulls::Mysql),
            parse: headerless(),
        },
        VariantCase {
            tags: &["readbom.detect"],
            format: base.read_bom(ReadBom::Detect),
            parse: headerless(),
        },
        VariantCase {
            tags: &["readbom.preserve"],
            format: base.read_bom(ReadBom::Preserve),
            parse: headerless(),
        },
        VariantCase {
            tags: &["readbom.reject"],
            format: base.read_bom(ReadBom::Reject),
            parse: headerless(),
        },
        VariantCase {
            tags: &["blank.preserve"],
            format: base.blank_records(BlankRecords::Preserve),
            parse: headerless(),
        },
        VariantCase {
            tags: &["blank.skip"],
            format: base.blank_records(BlankRecords::Skip),
            parse: headerless(),
        },
        VariantCase {
            tags: &["syntax.strict"],
            format: base.syntax(Syntax::Strict),
            parse: headerless(),
        },
        VariantCase {
            tags: &["recovery.quoting"],
            format: base
                .syntax(Syntax::Compatible(Recovery::NONE.union(Recovery::QUOTING)))
                .quoting(Quoting::Necessary),
            parse: headerless(),
        },
        VariantCase {
            tags: &["recovery.unquoted_quotes"],
            format: base
                .syntax(Syntax::Compatible(
                    Recovery::NONE.union(Recovery::QUOTING).union(Recovery::UNQUOTED_QUOTES),
                ))
                .quoting(Quoting::Necessary),
            parse: headerless(),
        },
        VariantCase {
            tags: &["recovery.any_backslash"],
            format: base
                .syntax(Syntax::Compatible(
                    Recovery::NONE.union(Recovery::QUOTING).union(Recovery::ANY_BACKSLASH_ESCAPE),
                ))
                .quoting(Quoting::Necessary),
            parse: headerless(),
        },
        VariantCase {
            tags: &["recovery.trailing_ws"],
            format: base
                .syntax(Syntax::Compatible(
                    Recovery::NONE
                        .union(Recovery::QUOTING)
                        .union(Recovery::TRAILING_WHITESPACE_AFTER_QUOTE),
                ))
                .quoting(Quoting::Necessary),
            parse: headerless(),
        },
        VariantCase {
            tags: &["trim.none"],
            format: base.trim(Whitespace::NONE),
            parse: headerless(),
        },
        VariantCase {
            tags: &["trim.fields"],
            format: base.trim(Whitespace::FIELDS),
            parse: headerless(),
        },
        VariantCase {
            tags: &["trim.headers"],
            format: base.trim(Whitespace::HEADERS),
            parse: headerless(),
        },
        VariantCase {
            tags: &["trim.all"],
            format: base.trim(Whitespace::ALL),
            parse: headerless(),
        },
        VariantCase {
            tags: &["trim.unquoted_only"],
            format: base.trim(Whitespace::ALL.unquoted_only()),
            parse: headerless(),
        },
        VariantCase {
            tags: &["skip_initial_space"],
            format: base.initial_space(InitialSpace::Skip),
            parse: headerless(),
        },
        VariantCase {
            tags: &["comment.none"],
            format: base.comment(None),
            parse: headerless(),
        },
        VariantCase {
            tags: &["comment.some"],
            format: base.comment(Some(b'#')),
            parse: headerless(),
        },
        VariantCase {
            tags: &["headers.none"],
            format: base,
            parse: ParseOptions::new().headers(Headers::None),
        },
        VariantCase {
            tags: &["headers.first"],
            format: base,
            parse: ParseOptions::new().headers(Headers::FirstRecord),
        },
        VariantCase {
            tags: &["headers.provided"],
            format: base,
            parse: ParseOptions::new().headers(Headers::Provided(ByteRecord::from_iter([b"h0".as_slice(), b"h1"]))),
        },
        VariantCase {
            tags: &["fieldcount.flexible"],
            format: base,
            parse: ParseOptions::new().headers(Headers::None).field_count(FieldCount::Flexible),
        },
        VariantCase {
            tags: &["fieldcount.matchfirst"],
            format: base,
            parse: ParseOptions::new().headers(Headers::None).field_count(FieldCount::MatchFirst),
        },
        VariantCase {
            tags: &["fieldcount.exact"],
            format: base,
            parse: ParseOptions::new().headers(Headers::None).field_count(FieldCount::Exact(2)),
        },
        VariantCase {
            tags: &["bufcap.parse.nondefault"],
            format: base,
            parse: ParseOptions::new().headers(Headers::None).buffer_capacity(3),
        },
    ];

    #[cfg(feature = "multibyte")]
    let cases = {
        let mut cases = cases;
        cases.push(VariantCase {
            tags: &["delimiter.multibyte"],
            format: base.delimiter_sequence(b"||"),
            parse: headerless(),
        });
        cases.push(VariantCase {
            tags: &["ending.multibyte"],
            format: base.record_ending_sequence(b"@@"),
            parse: headerless(),
        });
        cases
    };

    cases
}

/// The separators to render a benign document for a variant case.
fn separators_for(tags: &[&str]) -> (Vec<u8>, Vec<u8>) {
    let mut delimiter = vec![b','];
    let mut ending = vec![b'\n'];
    for tag in tags {
        match *tag {
            "ending.crlf" => ending = vec![b'\r', b'\n'],
            "ending.byte" => ending = vec![b'|'],
            "delimiter.multibyte" => delimiter = vec![b'|', b'|'],
            "ending.multibyte" => ending = vec![b'@', b'@'],
            _ => {}
        }
    }
    (delimiter, ending)
}

/// Expected data rows once headers are accounted for.
///
/// [`BENIGN`] is two records; only `Headers::FirstRecord` consumes the first
/// as a header row, so every other configuration yields both.
fn expected_benign_rows(tags: &[&str]) -> Rows {
    let slice: &[[&[u8]; 2]] = if tags.contains(&"headers.first") {
        &BENIGN[1..]
    } else {
        &BENIGN[..]
    };
    slice.iter().map(|row| row.iter().map(|field| field.to_vec()).collect()).collect()
}

/// Configuration smoke test across the curated subset of public parser option
/// variants assembled by [`variant_cases`].
#[test]
fn valid_domain_reaches_every_public_variant() {
    for case in variant_cases() {
        assert_eq!(
            case.format.invalidity(),
            None,
            "variant case {:?} built an invalid format",
            case.tags,
        );

        let (delimiter, ending) = separators_for(case.tags);
        let document = benign_document(&delimiter, &ending);
        let expected = expected_benign_rows(case.tags);

        let slice = parse_slice(&document, case.format, case.parse.clone()).expect("slice parser accepted a valid config");
        let streaming = parse_streaming(&document, case.format, case.parse.clone()).expect("io parser accepted a valid config");
        let push =
            parse_push(&document, case.format, case.parse.clone(), document.len().max(1)).expect("push parser accepted a valid config");

        assert_eq!(slice, expected, "slice fields for {:?}", case.tags);
        assert_eq!(slice, streaming, "slice/io disagreed for {:?}", case.tags);
        assert_eq!(slice, push, "slice/push disagreed for {:?}", case.tags);
    }
}

/// Every public writer body emits the expected bytes under the default flexible policy.
#[test]
fn valid_domain_writes_through_every_emitter_body() {
    let base = FormatOptions::CSV;
    let memory = GlobalPool::new();

    let mut vec_emitter = BytesWriter::with_options(base, EmitOptions::new(), &memory).expect("bytes writer constructs");
    vec_emitter.push(BENIGN[0]).expect("bytes write");
    assert_eq!(vec_emitter.finish_vec().expect("finish"), b"alpha,bravo\n");

    let mut io_emitter = IoWriter::with_options(Vec::new(), base, EmitOptions::new(), &memory).expect("io writer constructs");
    io_emitter.push(BENIGN[0]).expect("io write");
    io_emitter.finish().expect("finish");
    assert_eq!(io_emitter.into_inner().expect("inner"), b"alpha,bravo\n");

    let mut push_emitter = RecordWriter::with_options(base, EmitOptions::new(), &memory).expect("record writer constructs");
    let mut push_out = Vec::new();
    for chunk in push_emitter.push(BENIGN[0]).expect("record write") {
        push_out.extend_from_slice(&chunk.to_vec());
    }
    if let Some(chunk) = push_emitter.finish().expect("finish") {
        push_out.extend_from_slice(&chunk.to_vec());
    }
    assert_eq!(push_out, b"alpha,bravo\n");
}

/// `WriteBom::Emit` prepends a UTF-8 BOM and `WriteBom::Omit` does not.
#[test]
fn valid_domain_emits_and_omits_bom() {
    let base = FormatOptions::CSV;
    let memory = GlobalPool::new();
    let bom = b"\xEF\xBB\xBF";

    let omit = {
        let mut emitter = BytesWriter::with_options(base.write_bom(WriteBom::Omit), EmitOptions::new(), &memory).expect("omit writer");
        emitter.push(BENIGN[0]).expect("omit write");
        emitter.finish_vec().expect("finish")
    };
    assert!(!omit.starts_with(bom), "WriteBom::Omit must not write a BOM");

    let emit = {
        let mut emitter = BytesWriter::with_options(base.write_bom(WriteBom::Emit), EmitOptions::new(), &memory).expect("emit writer");
        emitter.push(BENIGN[0]).expect("emit write");
        emitter.finish_vec().expect("finish")
    };
    assert!(emit.starts_with(bom), "WriteBom::Emit must write a BOM");
}

/// Writer field-count policies accept arbitrary widths under `Flexible` and
/// reject mismatched widths under `MatchFirst` and `Exact`.
#[test]
fn valid_domain_enforces_emitter_field_count_policies() {
    let base = FormatOptions::CSV;
    let memory = GlobalPool::new();

    let mut flexible =
        BytesWriter::with_options(base, EmitOptions::new().field_count(FieldCount::Flexible), &memory).expect("flexible writer");
    flexible.push(BENIGN[0]).expect("flexible two");
    flexible.push([b"solo".as_slice()]).expect("flexible one");

    let mut match_first =
        BytesWriter::with_options(base, EmitOptions::new().field_count(FieldCount::MatchFirst), &memory).expect("matchfirst writer");
    match_first.push(BENIGN[0]).expect("matchfirst two");
    assert!(
        match_first.push([b"solo".as_slice()]).is_err(),
        "MatchFirst must reject a differing width",
    );

    let mut exact = BytesWriter::with_options(base, EmitOptions::new().field_count(FieldCount::Exact(2)), &memory).expect("exact writer");
    exact.push(BENIGN[0]).expect("exact two");
    assert!(exact.push([b"solo".as_slice()]).is_err(), "Exact(2) must reject a one-field record");
}

/// Non-default writer output chunking flushes complete records through the buffered sink.
#[test]
fn valid_domain_handles_nondefault_output_chunk_size() {
    let base = FormatOptions::CSV;
    let memory = GlobalPool::new();

    let mut buffered = IoWriter::with_options(
        Vec::new(),
        base,
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(1).expect("non-zero")),
        &memory,
    )
    .expect("buffered writer");
    buffered.push(BENIGN[0]).expect("buffered write");
    buffered.push(BENIGN[1]).expect("buffered write");
    buffered.finish().expect("finish");
    assert_eq!(buffered.into_inner().expect("inner"), b"alpha,bravo\ncharlie,delta\n");
}

/// Nullable writer encoding formats present and NULL fields under PostgreSQL CSV rules.
#[test]
fn valid_domain_encodes_nullable_records() {
    let base = FormatOptions::CSV;
    let memory = GlobalPool::new();

    let mut nullable = BytesWriter::with_options(
        base.nulls(Nulls::PostgresCsv).quoting(Quoting::Necessary),
        EmitOptions::new(),
        &memory,
    )
    .expect("nullable writer");
    nullable.push_nullable([Some(b"present".as_slice()), None]).expect("nullable write");
    assert_eq!(nullable.finish_vec().expect("nullable finish"), b"present,\n");
}

/// The representative formats a raw-byte document is read under, chosen to
/// span the distinct kernels: default CSV, tab, backslash-escaped, comment-and-
/// blank handling, and strict CRLF.
const fn representative_formats() -> [FormatOptions; 7] {
    [
        FormatOptions::CSV,
        FormatOptions::TSV,
        FormatOptions::BACKSLASH_CSV,
        FormatOptions::COMMENTED_CSV,
        FormatOptions::RFC4180,
        FormatOptions::MYSQL,
        FormatOptions::POSTGRES_COPY_CSV,
    ]
}

/// Assert that slice, I/O, 1-byte push, and whole-chunk push reads agree on
/// `bytes` under every representative format.
fn assert_front_ends_agree(bytes: &[u8]) {
    for format in representative_formats() {
        common::assert_snapshot_parity(bytes, format, &ParseOptions::new().headers(Headers::None));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn raw_parsing_across_front_ends() {
    bounded!().for_each(assert_front_ends_agree);
}

/// A CRLF record whose CR ends one 32-byte kernel block and whose LF opens the
/// next: record 2 starts at byte 2, its CR is byte 33, and its LF is byte 34.
#[test]
fn raw_parsing_strips_a_cr_that_ends_a_kernel_block() {
    let mut bytes = b"a\n".to_vec();
    bytes.extend_from_slice(b"b,");
    bytes.extend_from_slice(&[b'c'; 29]);
    bytes.extend_from_slice(b"\r\n");
    bytes.extend_from_slice(&[b'd'; 32]);
    bytes.extend_from_slice(b"\n");
    assert_eq!(&bytes[33..35], b"\r\n");

    assert_front_ends_agree(&bytes);
    let rows =
        parse_push(&bytes, FormatOptions::CSV, ParseOptions::new().headers(Headers::None), bytes.len()).expect("plain CRLF records parse");
    assert_eq!(
        rows,
        vec![vec![b"a".to_vec()], vec![b"b".to_vec(), vec![b'c'; 29]], vec![vec![b'd'; 32]],]
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn parse_emit_round_trip() {
    bounded!().for_each(|bytes: &[u8]| {
        let format = FormatOptions::CSV;
        let Ok(rows) = parse_slice(bytes, format, ParseOptions::new().headers(Headers::None)) else {
            return;
        };
        // Re-emit the parsed records verbatim and read them back; a record set
        // that parsed cleanly must survive the writer/reader pair unchanged.
        let memory = GlobalPool::new();
        let mut emitter =
            BytesWriter::with_options(format, EmitOptions::new().headers(WriteHeaders::None), &memory).expect("csv writer constructs");
        for row in &rows {
            emitter.push(row.iter().map(Vec::as_slice)).expect("re-emit a parsed record");
        }
        let reemitted = emitter.finish_vec().expect("finish writer");
        let reparsed = parse_slice(&reemitted, format, ParseOptions::new().headers(Headers::None)).expect("re-parse emitter output");
        assert_eq!(rows, reparsed, "round trip changed {bytes:?}");
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn filter_matches_manual_scan() {
    bounded!().for_each(|bytes: &[u8]| {
        let selector = usize::from(bytes.first().copied().unwrap_or(0));
        let formats = [
            FormatOptions::CSV,
            FormatOptions::MYSQL,
            FormatOptions::POSTGRES_COPY_CSV,
            FormatOptions::BACKSLASH_CSV,
            FormatOptions::COMMENTED_CSV,
        ];
        let format = formats[selector % formats.len()].read_bom([ReadBom::Detect, ReadBom::Preserve, ReadBom::Reject][selector % 3]);
        let options = ParseOptions::new()
            .headers(if selector & 1 == 0 { Headers::None } else { Headers::FirstRecord })
            .limits(if selector & 2 == 0 {
                Limits::DEFAULT
            } else {
                Limits::new(32, 8, 4)
            })
            .field_count([FieldCount::Flexible, FieldCount::MatchFirst, FieldCount::Exact(2)][selector % 3]);
        let predicate = Predicate::equals(0, b"US".as_slice());
        let expected = parse_snapshots(bytes, format, options.clone(), FrontEnd::Slice, ReadPath::Bytes, None).map(|rows| {
            rows.into_iter()
                .filter(|row| {
                    let field = if row.nulls.first() == Some(&true) {
                        None
                    } else {
                        row.fields.first().map(Vec::as_slice)
                    };
                    predicate.matches_field(field)
                })
                .collect::<Vec<_>>()
        });
        for frontend in [
            FrontEnd::Slice,
            FrontEnd::Io(1),
            FrontEnd::Io(64),
            FrontEnd::Push(1),
            FrontEnd::Push(64),
        ] {
            assert_eq!(
                parse_snapshots(bytes, format, options.clone(), frontend, ReadPath::Bytes, Some(&predicate)),
                expected,
                "filter/manual {frontend:?}/{format:?}/{options:?}: {bytes:?}",
            );
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn filtering_preserves_validation_with_limits_and_field_counts() {
    bounded!().for_each(|bytes: &[u8]| {
        let input: Vec<u8> = bytes.iter().map(|byte| b"nx,\n"[usize::from(*byte % 4)]).collect();
        let format = FormatOptions::CSV;
        let predicate = Predicate::equals(0, "x");
        for policy in [FieldCount::Flexible, FieldCount::MatchFirst, FieldCount::Exact(2)] {
            let options = ParseOptions::new()
                .headers(Headers::None)
                .limits(Limits::new(32, 8, 4))
                .field_count(policy);
            let expected = parse_slice(&input, format, options.clone()).map(|rows| {
                rows.into_iter()
                    .filter(|row| predicate.matches_field(row.first().map(Vec::as_slice)))
                    .collect()
            });
            let expected = Outcome::from_result(expected);
            for frontend in [FrontEnd::Slice, FrontEnd::Io(64), FrontEnd::Push(input.len().max(1))] {
                let got = match parse_snapshots(&input, format, options.clone(), frontend, ReadPath::Borrowed, Some(&predicate)) {
                    Ok(rows) => Outcome::Parsed(rows.into_iter().map(|row| row.fields).collect()),
                    Err((kind, _)) => Outcome::Failed(kind),
                };
                assert_eq!(got, expected, "filtering {frontend:?}/{policy:?}");
            }
        }
    });
}

fn drain_push_reader(mut active: ByteReader, payload: &[u8], chunk_size: usize) -> (Outcome, Option<ByteReader>) {
    let mut rows = Rows::new();
    for chunk in payload.chunks(chunk_size) {
        match active.push(chunk) {
            Ok(mut items) => loop {
                match items.next_line() {
                    Ok(Some(mut line)) => match line.record() {
                        Ok(record) => rows.push(record.iter().map(<[u8]>::to_vec).collect()),
                        Err(error) => return (Outcome::Failed(error.kind()), None),
                    },
                    Ok(None) => break,
                    Err(error) => return (Outcome::Failed(error.kind()), None),
                }
            },
            Err(error) => return (Outcome::Failed(error.kind()), None),
        }
    }
    match active.finish() {
        Ok(mut items) => {
            loop {
                match items.next_line() {
                    Ok(Some(mut line)) => match line.record() {
                        Ok(record) => rows.push(record.iter().map(<[u8]>::to_vec).collect()),
                        Err(error) => return (Outcome::Failed(error.kind()), None),
                    },
                    Ok(None) => break,
                    Err(error) => return (Outcome::Failed(error.kind()), None),
                }
            }
            (Outcome::Parsed(rows), items.into_reset_reader())
        }
        Err(error) => (Outcome::Failed(error.kind()), None),
    }
}

/// Bounded property covering `ByteReader` lifecycle transitions: push, bounded
/// drain, early drop, `reset`, `seek_to`, `finish`, and `into_reset_reader`.
#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn push_reader_lifecycle_transitions_agree_with_slice_parser() {
    bounded!().for_each(|bytes: &[u8]| {
        let split = bytes.len().min(12);
        let actions = &bytes[..split];
        let payload = &bytes[split..bytes.len().min(split + 256)];
        let format = FormatOptions::CSV;
        let options = ParseOptions::new().headers(Headers::None);

        let mut reader = ByteReader::with_options(format, options.clone()).expect("valid csv push reader");
        let mut offset = 0usize;
        let mut scratch = ByteRecord::new();

        for &action in actions {
            let chunk_len = usize::from((action >> 3) % 16) + 1;
            match action % 6 {
                0 => {
                    let end = (offset + chunk_len).min(payload.len());
                    if let Ok(mut items) = reader.push(&payload[offset..end]) {
                        for _ in 0..2 {
                            match items.next_line() {
                                Ok(Some(mut line)) => {
                                    let _ = line.record();
                                }
                                Ok(None) | Err(_) => break,
                            }
                        }
                    }
                    offset = end;
                }
                1 => {
                    let end = (offset + chunk_len).min(payload.len());
                    if let Ok(mut items) = reader.push(&payload[offset..end]) {
                        while let Ok(Some(mut line)) = items.next_line() {
                            let _ = line.record();
                        }
                    }
                    offset = end;
                }
                2 => {
                    reader.reset();
                    offset = 0;
                }
                3 => {
                    let target = Location {
                        byte: offset,
                        line: 1,
                        record: 0,
                        field: 0,
                    };
                    let _ = reader.seek_to(target);
                }
                4 => {
                    reader = if let Ok(mut items) = reader.finish() {
                        while let Ok(Some(mut line)) = items.next_line() {
                            let _ = line.record();
                        }
                        items
                            .into_reset_reader()
                            .unwrap_or_else(|| ByteReader::with_options(format, options.clone()).expect("valid csv push reader"))
                    } else {
                        ByteReader::with_options(format, options.clone()).expect("valid csv push reader")
                    };
                    offset = 0;
                }
                _ => {
                    let end = (offset + chunk_len).min(payload.len());
                    if let Ok(mut items) = reader.push(&payload[offset..end]) {
                        let _ = items.read_byte_record_into(&mut scratch);
                    }
                    reader.reset();
                    offset = 0;
                }
            }
        }

        // After any lifecycle sequence, reset and parse the full payload to
        // verify full agreement with `SliceReader`, then reuse via
        // `into_reset_reader` when finishing cleanly.
        let expected = Outcome::from_result(parse_slice(payload, format, options));
        let chunk_size = usize::from(bytes.first().copied().unwrap_or(1) % 16).max(1);

        reader.reset();
        let (first_outcome, reused) = drain_push_reader(reader, payload, chunk_size);
        assert_eq!(first_outcome, expected, "post-lifecycle push reader disagreed on {payload:?}");
        if let Some(reused) = reused {
            let (second_outcome, _) = drain_push_reader(reused, payload, chunk_size);
            assert_eq!(second_outcome, expected, "into_reset_reader disagreed on {payload:?}");
        }
    });
}

#[cfg(feature = "parallel")]
type ParallelRow = (Vec<Vec<u8>>, std::ops::Range<usize>, u64);

#[cfg(feature = "parallel")]
type ParallelOutcome = Result<Vec<ParallelRow>, (ErrorKind, Location)>;

/// Bounded property comparing `ParallelParser` against `SliceReader` on
/// ordered record fields, byte ranges, record indices, and first parse error.
#[cfg(feature = "parallel")]
#[test]
#[cfg_attr(
    miri,
    ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
)]
fn parallel_parser_agrees_with_slice_parser() {
    bounded!().for_each(|bytes: &[u8]| {
        let Some((&selector, rest)) = bytes.split_first() else {
            return;
        };
        let input = &rest[..rest.len().min(4096)];
        let formats = [
            FormatOptions::CSV,
            FormatOptions::TSV,
            FormatOptions::RFC4180,
            FormatOptions::POSTGRES_COPY_CSV,
            FormatOptions::CSV.delimiter(b';'),
        ];
        let format = formats[usize::from(selector) % formats.len()];
        let headers = if selector & 1 == 0 { Headers::None } else { Headers::FirstRecord };
        let threads = usize::from((selector >> 1) % 3) + 1;
        let options = ParseOptions::new().headers(headers.clone());

        let serial: ParallelOutcome = (|| {
            let mut reader = SliceReader::with_options(input, format, options.clone()).map_err(|e| (e.kind(), e.location()))?;
            let mut rows = Vec::new();
            while let Some(mut line) = reader.next_line().map_err(|e| (e.kind(), e.location()))? {
                let record = line.record().map_err(|e| (e.kind(), e.location()))?;
                rows.push((record.iter().map(<[u8]>::to_vec).collect(), record.byte_range(), record.index()));
            }
            Ok(rows)
        })();

        let parallel_parser = ParallelParser::builder_with_options(format, options)
            .threads(core::num::NonZeroUsize::new(threads).expect("fuzz threads >= 1"))
            .parallel_threshold(0)
            .build()
            .expect("valid parallel configuration");
        let parallel: ParallelOutcome = parallel_parser
            .byte_records(input)
            .map(|records| {
                records
                    .into_iter()
                    .map(|record| (record.iter().map(<[u8]>::to_vec).collect(), record.byte_range(), record.index()))
                    .collect()
            })
            .map_err(|e| (e.kind(), e.location()));

        assert_eq!(
            parallel, serial,
            "parallel/serial disagreed (threads={threads}, format={format:?}, headers={headers:?}) on {input:?}"
        );
    });
}

/// Native and Serde typed round-trips over the same arbitrary bytes.
///
/// Feature-gated because it needs both the derive macros (native path) and the
/// Serde integration. The round trips decode positionally (`Headers::None`) so
/// an arbitrary document has a real chance of yielding typed rows rather than
/// failing header validation on almost every input. The agreement tests decode
/// one twin type with both front ends, with and without a header record, and
/// compare every outcome, failures included.
#[cfg(all(feature = "serde", feature = "derive"))]
mod typed {
    use coseva::config::{EmitOptions, FormatOptions, Headers, ParseOptions, WriteHeaders};
    use coseva::encoding::{CsvDecode, CsvEncode};
    use coseva::serde::{deserialize_from_slice, serialize_to_vec};
    use coseva::stream::adapters::SliceReader;
    use coseva::{Error, ErrorKind, decode_from_slice, encode_to_vec};
    use serde::{Deserialize, Serialize};

    use super::BOUNDED_ITERATIONS;

    /// The native typed shape: three fields the derive maps by position.
    #[derive(Debug, Clone, PartialEq, Eq, CsvDecode, CsvEncode)]
    struct NativeRow {
        name: String,
        count: i64,
        flag: bool,
    }

    /// The Serde typed shape: a tuple, which maps positionally without headers.
    type SerdeRow = (String, i64, bool);

    fn parse_options() -> ParseOptions {
        ParseOptions::new().headers(Headers::None)
    }

    fn emit_options() -> EmitOptions {
        EmitOptions::new().headers(WriteHeaders::None)
    }

    /// Decode every record, returning `None` if any record fails so that a
    /// round-trip is asserted only on a document that fully typed.
    fn decode_all_native(bytes: &[u8]) -> Option<Vec<NativeRow>> {
        let iter = decode_from_slice::<NativeRow, _>(bytes, FormatOptions::CSV, parse_options()).ok()?;
        iter.collect::<Result<Vec<_>, _>>().ok()
    }

    fn decode_all_serde(bytes: &[u8]) -> Option<Vec<SerdeRow>> {
        let iter = deserialize_from_slice::<SerdeRow, _>(bytes, FormatOptions::CSV, parse_options()).ok()?;
        iter.collect::<Result<Vec<_>, _>>().ok()
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
    )]
    fn native_typed_round_trip() {
        bolero::check!().with_iterations(BOUNDED_ITERATIONS).for_each(|bytes: &[u8]| {
            let Some(rows) = decode_all_native(bytes) else {
                return;
            };
            let encoded = encode_to_vec(rows.clone(), FormatOptions::CSV, emit_options()).expect("re-encode typed rows");
            let decoded = decode_all_native(&encoded).expect("re-decode native typed output");
            assert_eq!(rows, decoded, "native typed round trip changed {bytes:?}");
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
    )]
    fn serde_typed_round_trip() {
        bolero::check!().with_iterations(BOUNDED_ITERATIONS).for_each(|bytes: &[u8]| {
            let Some(rows) = decode_all_serde(bytes) else {
                return;
            };
            let encoded = serialize_to_vec(rows.clone(), FormatOptions::CSV, emit_options()).expect("re-serialize typed rows");
            let decoded = decode_all_serde(&encoded).expect("re-deserialize Serde typed output");
            assert_eq!(rows, decoded, "Serde typed round trip changed {bytes:?}");
        });
    }

    /// One shape both front ends decode, so their outcomes compare field for
    /// field: text, an integer, an optional integer, a float, and a flag.
    #[derive(Debug, Clone, CsvDecode, CsvEncode, Deserialize, Serialize)]
    struct TwinRow {
        name: String,
        count: u64,
        score: Option<u32>,
        ratio: f64,
        flag: bool,
    }

    #[test]
    fn twin_structs_ignore_a_leading_column_without_shifting_values() {
        let input = b"ignored,name,count,score,ratio,flag\nskip,alpha,1,2,1.5,true\nskip,beta,2,3,2.5,false\n";
        let mut parser = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new()).unwrap();
        for (name, count, score, ratio, flag) in [("alpha", 1, Some(2), 1.5_f64, true), ("beta", 2, Some(3), 2.5_f64, false)] {
            let mut line = parser.next_line().unwrap().unwrap();
            let row = line.deserialized::<TwinRow>().unwrap();
            assert_eq!(twin_bits(row), (name.to_owned(), count, score, ratio.to_bits(), flag));
        }
        assert!(parser.next_line().unwrap().is_none());
    }

    /// The header names of [`TwinRow`], in declaration order.
    const TWIN_COLUMNS: [&[u8]; 5] = [b"name", b"count", b"score", b"ratio", b"flag"];

    /// A decoded [`TwinRow`] with the float as raw bits, so values compare
    /// bit for bit.
    type TwinBits = (String, u64, Option<u32>, u64, bool);

    fn twin_bits(row: TwinRow) -> TwinBits {
        (row.name, row.count, row.score, row.ratio.to_bits(), row.flag)
    }

    /// Per-record outcomes up to and including the first failure, with a
    /// construction failure as the only outcome.
    fn twin_outcomes<I>(rows: Result<I, Error>) -> Vec<Result<TwinBits, Error>>
    where
        I: Iterator<Item = Result<TwinRow, Error>>,
    {
        let mut outcomes = Vec::new();
        match rows {
            Err(error) => outcomes.push(Err(error)),
            Ok(rows) => {
                for row in rows {
                    let failed = row.is_err();
                    outcomes.push(row.map(twin_bits));
                    if failed {
                        break;
                    }
                }
            }
        }
        outcomes
    }

    /// The raw records a document holds before any parse error, with a NULL
    /// field as `None`.
    fn raw_records(bytes: &[u8], format: FormatOptions) -> Vec<Vec<Option<Vec<u8>>>> {
        let mut records = Vec::new();
        let Ok(mut parser) = SliceReader::with_options(bytes, format, ParseOptions::new().headers(Headers::None)) else {
            return records;
        };
        while let Ok(Some(mut line)) = parser.next_line() {
            let Ok(record) = line.record() else {
                break;
            };
            records.push(
                (0..record.len())
                    .map(|index| match record.is_null(index) {
                        Some(true) => None,
                        _ => record.get(index).map(<[u8]>::to_vec),
                    })
                    .collect(),
            );
        }
        records
    }

    /// A documented way the front ends disagree on one record.
    ///
    /// Each entry names the documentation that sets the two behaviors apart,
    /// and which front end succeeds. Any other disagreement fails the test.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Difference {
        /// Without NULL recognition, a native `Option<T>` decodes an empty
        /// field as `None` (`DecodeField for Option<T>`), while Serde decodes
        /// present empty bytes as `Some(T)` (the `serde` module docs) and the
        /// empty integer then fails.
        EmptyOptionalField,
        /// Serde rejects fields past the struct's columns with
        /// `FieldCountMismatch` (the `serde` module docs), while native
        /// decoding reads only the columns the type names (`Line::decoded`).
        TrailingFields,
        /// A header with no `score` column: native header mapping reports
        /// `MissingHeader` for every named field, while Serde's derive fills an
        /// absent `Option` field with `None`.
        MissingOptionalHeader,
        /// Serde validates header names as UTF-8 and fails a record that
        /// reaches a column whose name is not (`StructCache`), while native
        /// mapping compares header bytes and ignores columns it does not name.
        NonUtf8Header,
        /// Native decoding resolves the header mapping once for the run,
        /// before the first record (`DecodedRecords`), so a header that lacks
        /// or repeats a named column fails even with no data record, while
        /// Serde maps each record and yields nothing.
        EagerHeaderMapping,
    }

    impl Difference {
        /// Whether native decoding is the side that succeeds.
        const fn native_succeeds(self) -> bool {
            match self {
                Self::EmptyOptionalField | Self::TrailingFields | Self::NonUtf8Header => true,
                Self::MissingOptionalHeader | Self::EagerHeaderMapping => false,
            }
        }

        /// Whether `error` carries the `ErrorKind` documented for this difference.
        fn matches_error(self, error: &Error) -> bool {
            match self {
                Self::EmptyOptionalField | Self::NonUtf8Header => matches!(error.kind(), ErrorKind::Serde),
                Self::TrailingFields => matches!(error.kind(), ErrorKind::FieldCountMismatch { .. }),
                Self::MissingOptionalHeader => matches!(error.kind(), ErrorKind::MissingHeader),
                Self::EagerHeaderMapping => matches!(error.kind(), ErrorKind::MissingHeader | ErrorKind::DuplicateHeader),
            }
        }
    }

    /// The documented differences that apply to `record`, given the header
    /// record when the document has one.
    fn documented_differences(header: Option<&[Option<Vec<u8>>]>, record: &[Option<Vec<u8>>], null_aware: bool) -> Vec<Difference> {
        let names: Option<Vec<&[u8]>> = header.map(|header| header.iter().map(|name| name.as_deref().unwrap_or_default()).collect());
        let column = |field: usize| match &names {
            Some(names) => names.iter().position(|name| *name == TWIN_COLUMNS[field]),
            None => Some(field),
        };
        let width = names.as_ref().map_or(TWIN_COLUMNS.len(), Vec::len);

        let mut differences = Vec::new();
        let empty_score = column(2)
            .and_then(|index| record.get(index))
            .is_some_and(|field| field.as_deref() == Some(b"".as_slice()));
        if !null_aware && empty_score {
            differences.push(Difference::EmptyOptionalField);
        }
        if record.len() > width {
            differences.push(Difference::TrailingFields);
        }
        if let Some(names) = &names {
            if column(2).is_none() {
                differences.push(Difference::MissingOptionalHeader);
            }
            if names.iter().any(|name| core::str::from_utf8(name).is_err()) {
                differences.push(Difference::NonUtf8Header);
            }
        }
        differences
    }

    /// Whether native header mapping fails for `header`: a named column is
    /// absent or appears twice.
    fn header_mapping_fails(header: &[Option<Vec<u8>>]) -> bool {
        TWIN_COLUMNS
            .iter()
            .any(|column| header.iter().filter(|name| name.as_deref().unwrap_or_default() == *column).count() != 1)
    }

    /// Decode `bytes` with both front ends and fail unless they agree record
    /// for record, or disagree only as a documented difference allows.
    ///
    /// The first record is the header when `first_record` holds; otherwise the
    /// document is headerless. Returns the difference that excused a
    /// disagreement, if any.
    fn assert_twins_agree(bytes: &[u8], dialect: TwinFormat, first_record: bool) -> Option<Difference> {
        let format = dialect.options();
        let headers = if first_record { Headers::FirstRecord } else { Headers::None };
        let options = ParseOptions::new().headers(headers.clone());
        let native = twin_outcomes(decode_from_slice::<TwinRow, _>(bytes, format, options.clone()));
        let serde = twin_outcomes(deserialize_from_slice::<TwinRow, _>(bytes, format, options));
        let raw = raw_records(bytes, format);
        let (header, data) = if first_record {
            match raw.split_first() {
                Some((header, data)) => (Some(header.as_slice()), data),
                None => (None, &[] as &[Vec<Option<Vec<u8>>>]),
            }
        } else {
            (None, raw.as_slice())
        };

        for (index, pair) in native.iter().zip(&serde).enumerate() {
            match pair {
                (Ok(native_row), Ok(serde_row)) => assert_eq!(
                    native_row, serde_row,
                    "native and Serde decoded record {index} differently from {bytes:?} \
                     ({headers:?}, {format:?})"
                ),
                (Err(_), Err(_)) => {}
                (native_outcome, serde_outcome) => {
                    let failing_error = native_outcome
                        .as_ref()
                        .err()
                        .or_else(|| serde_outcome.as_ref().err())
                        .expect("one side failed");
                    let differences = data
                        .get(index)
                        .map_or_else(Vec::new, |record| documented_differences(header, record, dialect.null_aware()));
                    let excuse = differences.into_iter().find(|difference| {
                        difference.native_succeeds() == native_outcome.is_ok() && difference.matches_error(failing_error)
                    });
                    assert!(
                        excuse.is_some(),
                        "native {native_outcome:?} and Serde {serde_outcome:?} disagree on record \
                         {index} of {bytes:?} ({headers:?}, {format:?}), and no documented \
                         difference covers it with the expected ErrorKind"
                    );
                    return excuse;
                }
            }
        }
        if native.len() == serde.len() + 1
            && let Some(Err(native_error)) = native.last()
            && serde.iter().all(Result::is_ok)
            && header.is_some_and(header_mapping_fails)
            && Difference::EagerHeaderMapping.matches_error(native_error)
        {
            return Some(Difference::EagerHeaderMapping);
        }
        assert_eq!(
            native.len(),
            serde.len(),
            "native and Serde yielded different record counts from {bytes:?} ({headers:?}, \
             {format:?}): {native:?} versus {serde:?}"
        );
        None
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Bolero reads its filesystem corpus; native fuzzing and cargo careful retain campaigns, and miri_unsafe retains compact parser cases"
    )]
    fn native_and_serde_agree_on_typed_rows() {
        bolero::check!().with_iterations(BOUNDED_ITERATIONS).for_each(|bytes: &[u8]| {
            assert_twins_agree(bytes, TwinFormat::Plain, false);
            assert_twins_agree(bytes, TwinFormat::Plain, true);
        });
    }

    /// A generated field: text bytes, or an explicit NULL.
    #[derive(Debug, Clone, Copy)]
    enum Cell {
        Text(&'static [u8]),
        Null,
    }

    /// Per column of [`TwinRow`], a value both front ends accept, then the
    /// edge values: empty, NULL, invalid UTF-8, out of range, and spellings
    /// one parser might accept and the other reject.
    const CELLS: [&[Cell]; 5] = [
        &[
            Cell::Text(b"ann"),
            Cell::Text(b""),
            Cell::Null,
            Cell::Text(b"\xffx"),
            Cell::Text(b"0"),
        ],
        &[
            Cell::Text(b"7"),
            Cell::Text(b""),
            Cell::Null,
            Cell::Text(b"-1"),
            Cell::Text(b"+5"),
            Cell::Text(b"007"),
            Cell::Text(b"18446744073709551615"),
            Cell::Text(b"18446744073709551616"),
            Cell::Text(b" 7"),
            Cell::Text(b"7.0"),
            Cell::Text(b"x"),
            Cell::Text(b"\xff"),
        ],
        &[
            Cell::Text(b"3"),
            Cell::Text(b""),
            Cell::Null,
            Cell::Text(b"+3"),
            Cell::Text(b"4294967295"),
            Cell::Text(b"4294967296"),
            Cell::Text(b"-3"),
            Cell::Text(b"x"),
            Cell::Text(b"\xff"),
        ],
        &[
            Cell::Text(b"1.5"),
            Cell::Text(b""),
            Cell::Null,
            Cell::Text(b"-0"),
            Cell::Text(b"+2"),
            Cell::Text(b".5"),
            Cell::Text(b"5."),
            Cell::Text(b"1e400"),
            Cell::Text(b"1e-400"),
            Cell::Text(b"NaN"),
            Cell::Text(b"-inf"),
            Cell::Text(b"Infinity"),
            Cell::Text(b"0x10"),
            Cell::Text(b"1_0"),
            Cell::Text(b" 1"),
            Cell::Text(b"x"),
            Cell::Text(b"\xff"),
        ],
        &[
            Cell::Text(b"true"),
            Cell::Text(b"false"),
            Cell::Text(b"1"),
            Cell::Text(b"0"),
            Cell::Text(b""),
            Cell::Null,
            Cell::Text(b"TRUE"),
            Cell::Text(b"yes"),
            Cell::Text(b"\xff"),
        ],
    ];

    /// Values for a header column [`TwinRow`] does not name.
    const EXTRA_CELLS: [Cell; 3] = [Cell::Text(b"z"), Cell::Text(b"\xff"), Cell::Null];

    /// Header layouts: declared order, reordered, an extra column, a missing
    /// optional column, a missing required column, a duplicated column, and a
    /// column whose name is not valid UTF-8.
    const LAYOUTS: [&[&[u8]]; 9] = [
        &[b"name", b"count", b"score", b"ratio", b"flag"],
        &[b"flag", b"ratio", b"score", b"count", b"name"],
        &[b"count", b"score", b"ratio", b"flag", b"name"],
        &[b"name", b"count", b"ratio", b"flag", b"score"],
        &[b"name", b"extra", b"count", b"score", b"ratio", b"flag"],
        &[b"name", b"count", b"ratio", b"flag"],
        &[b"count", b"score", b"ratio", b"flag"],
        &[b"name", b"count", b"score", b"ratio", b"flag", b"name"],
        &[b"name", b"count", b"score", b"ratio", b"flag", b"\xff"],
    ];

    /// A dialect with no NULLs, one with `PostgreSQL` CSV NULLs, and one with
    /// `MySQL` NULLs.
    #[derive(Debug, Clone, Copy)]
    enum TwinFormat {
        Plain,
        Postgres,
        Mysql,
    }

    impl TwinFormat {
        const ALL: [Self; 3] = [Self::Plain, Self::Postgres, Self::Mysql];

        const fn options(self) -> FormatOptions {
            match self {
                Self::Plain => FormatOptions::CSV,
                Self::Postgres => FormatOptions::POSTGRES_COPY_CSV,
                Self::Mysql => FormatOptions::MYSQL,
            }
        }

        const fn null_aware(self) -> bool {
            !matches!(self, Self::Plain)
        }

        const fn delimiter(self) -> u8 {
            match self {
                Self::Plain | Self::Postgres => b',',
                Self::Mysql => b'\t',
            }
        }

        /// The bytes that spell `cell`, or `None` when the dialect has no
        /// NULL.
        fn render(self, cell: Cell) -> Option<&'static [u8]> {
            match (self, cell) {
                (Self::Plain, Cell::Null) => None,
                (Self::Postgres, Cell::Null) => Some(b""),
                (Self::Postgres, Cell::Text(b"")) => Some(b"\"\""),
                (Self::Mysql, Cell::Null) => Some(b"\\N"),
                (_, Cell::Text(text)) => Some(text),
            }
        }
    }

    /// The cells a header column draws from.
    fn column_cells(name: &[u8]) -> &'static [Cell] {
        TWIN_COLUMNS
            .iter()
            .position(|column| *column == name)
            .map_or(&EXTRA_CELLS, |field| CELLS[field])
    }

    /// Append one line of `fields`, or return `None` when a field has no
    /// spelling in the dialect.
    fn push_line<'cell>(document: &mut Vec<u8>, format: TwinFormat, fields: impl IntoIterator<Item = &'cell Cell>) -> Option<()> {
        for (index, cell) in fields.into_iter().enumerate() {
            let bytes = format.render(*cell)?;
            if index != 0 {
                document.push(format.delimiter());
            }
            document.extend_from_slice(bytes);
        }
        document.push(b'\n');
        Some(())
    }

    /// Build a document from an optional header layout and its records.
    fn twin_document(format: TwinFormat, layout: Option<&[&'static [u8]]>, records: &[Vec<Cell>]) -> Option<Vec<u8>> {
        let mut document = Vec::new();
        if let Some(layout) = layout {
            let names: Vec<Cell> = layout.iter().map(|name| Cell::Text(name)).collect();
            push_line(&mut document, format, &names)?;
        }
        for record in records {
            push_line(&mut document, format, record)?;
        }
        Some(document)
    }

    /// The record shapes of one row: complete, one trailing field, and every
    /// non-empty prefix.
    fn shapes(row: &[Cell]) -> Vec<Vec<Cell>> {
        let mut long = row.to_vec();
        long.push(Cell::Text(b"z"));
        let mut shapes = vec![row.to_vec(), long];
        shapes.extend((1..row.len()).map(|len| row[..len].to_vec()));
        shapes
    }

    /// Every dialect, header mode, layout, and record shape, with each column
    /// in turn taking every one of its edge values while the others hold a
    /// valid value.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests cover the full typed-value matrix; derive, serde, and twin-struct regressions are the manual Miri targets"
    )]
    fn native_and_serde_agree_on_every_generated_column_value() {
        let mut documents = 0_usize;
        let mut excused = Vec::new();
        for format in TwinFormat::ALL {
            let layouts = LAYOUTS.iter().map(|layout| (true, *layout)).chain([(false, LAYOUTS[0])]);
            for (first_record, layout) in layouts {
                let header = first_record.then_some(layout);
                let valid: Vec<Cell> = layout.iter().map(|name| column_cells(name)[0]).collect();
                for (column, name) in layout.iter().enumerate() {
                    for cell in column_cells(name) {
                        let mut row = valid.clone();
                        row[column] = *cell;
                        for shape in shapes(&row) {
                            let Some(document) = twin_document(format, header, &[shape]) else {
                                continue;
                            };
                            excused.extend(assert_twins_agree(&document, format, first_record));
                            documents += 1;
                        }
                    }
                }
            }
        }
        assert!(documents > 5_000, "generated only {documents} documents");
        // Every allowlisted difference is reached, so none is stale.
        for difference in [
            Difference::EmptyOptionalField,
            Difference::TrailingFields,
            Difference::MissingOptionalHeader,
            Difference::NonUtf8Header,
        ] {
            assert!(excused.contains(&difference), "no generated document reached {difference:?}");
        }
    }

    /// Multi-record documents whose every field draws an edge value, from a
    /// fixed seed so a failure replays.
    #[test]
    fn native_and_serde_agree_on_generated_mixed_documents() {
        let mut excused = Vec::new();
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % u64::try_from(bound).expect("bound fits u64")).expect("index fits usize")
        };
        for _ in 0..if cfg!(miri) { 64 } else { 3_000 } {
            let format = TwinFormat::ALL[next(TwinFormat::ALL.len())];
            let layout = LAYOUTS[next(LAYOUTS.len())];
            let first_record = next(4) != 0;
            let layout = if first_record { layout } else { LAYOUTS[0] };
            let records: Vec<Vec<Cell>> = (0..next(4))
                .map(|_| {
                    let mut row: Vec<Cell> = layout
                        .iter()
                        .map(|name| {
                            let cells = column_cells(name);
                            cells[next(cells.len())]
                        })
                        .collect();
                    let shape_count = 2 + row.len().saturating_sub(1);
                    match next(shape_count) {
                        0 => {}
                        1 => row.push(Cell::Text(b"z")),
                        prefix => row.truncate(prefix - 1),
                    }
                    row
                })
                .collect();
            let header = first_record.then_some(layout);
            if let Some(document) = twin_document(format, header, &records) {
                excused.extend(assert_twins_agree(&document, format, first_record));
            }
        }
        assert!(
            excused.contains(&Difference::EagerHeaderMapping),
            "no generated document reached {:?}",
            Difference::EagerHeaderMapping
        );
    }
}
