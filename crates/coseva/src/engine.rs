// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The window-scanning engine shared by every parser.

#[cfg(test)]
use core::cell::Cell;

#[cfg(target_arch = "x86_64")]
use coseva_unsafe::record;
mod access;
mod borrowed_parser;
mod construct;
mod cursor;
#[cfg(all(test, feature = "std"))]
mod differential_tests;
mod format_access;
mod framing;
mod header_lookup;
mod headers;
mod limits;
mod owned_parser;
mod record_parser;
#[cfg(test)]
mod remediation_tests;
mod scanner;

#[cfg(not(any(test, feature = "std")))]
use alloc::boxed::Box;
#[cfg(not(any(test, feature = "std")))]
use alloc::vec::Vec;
#[cfg(any(test, feature = "serde"))]
use core::mem;
use core::ops::ControlFlow;
use core::{fmt, iter};

use coseva_unsafe::record::PlainMaskCache;
use coseva_unsafe::storage::RecordStorage;
pub(crate) use headers::TypedMapping;

pub(crate) use self::header_lookup::{HeaderLookup, hash_name as hash_header_name};
use crate::byte_record::ByteRecord;
use crate::config::{BlankRecords, Dialect, Escape, FieldCount, Limits, Nulls, ParserSettings, RecordEnding, Syntax, Whitespace};
use crate::error::{Error, ErrorKind};
use crate::filter::Predicate;
use crate::format::FormatKind;
use crate::search::{Literal, count1};
#[cfg(any(test, feature = "serde"))]
use crate::serde::StructCache;
use crate::span::SpanStorage;

/// The literal to skip-scan for, if pushdown is sound for this configuration.
///
/// Record-terminator counting is only sound when comments, skipped blanks,
/// backslash escapes, strict CRLF handling, and multi-byte separators cannot
/// hide or synthesize one.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "inlining folds static format skip-literal checks into a constant bitmask test"
)]
pub(crate) fn skip_literal(dialect: Dialect, blank_records: BlankRecords, predicate: &Predicate) -> Option<&Literal> {
    if dialect.comment.is_some()
        || blank_records == BlankRecords::Skip
        || dialect.escape != Escape::DoubleQuote
        || dialect.record_ending == RecordEnding::CrLf
        || dialect.multibyte()
    {
        return None;
    }

    predicate
        .is_skippable_bytes(dialect.delimiter, dialect.quote, dialect.record_ending.byte())
        .then(|| predicate.prepared_literal())
}

/// Records walked before a filter scan that skipped nothing is retried.
///
/// Retrying sooner recovers earlier when a dense run gives way to a sparse one,
/// while retrying less often avoids repeated fruitless raw scans in dense data.
/// `16` is a chosen heuristic rather than a workload-specific invariant.
pub(crate) const FILTER_BACKOFF: u32 = 16;

/// The mark stripped from the start of a stream by [`crate::config::ReadBom::Detect`].
pub(crate) const BOM: &[u8] = b"\xEF\xBB\xBF";

#[cfg(test)]
std::thread_local! {
    static PHYSICAL_LINE_SCAN_BYTES: Cell<usize> = const { Cell::new(0) };
}

#[inline]
fn physical_line(input: &[u8], line_base: u64, line_origin: usize, byte: usize) -> u64 {
    let end = byte.min(input.len());
    let prefix = &input[line_origin.min(end)..end];
    #[cfg(test)]
    PHYSICAL_LINE_SCAN_BYTES.with(|count| count.set(count.get() + prefix.len()));
    line_base.saturating_add(count1(b'\n', prefix) as u64)
}

#[inline]
pub(crate) fn append_owned_segment(output: &mut RecordStorage, segment: &[u8]) {
    output.extend_bytes(segment);
}

/// Combine two candidate offsets, keeping the earlier one.
///
/// Used when [`RecordEnding::CrLf`] or an unquoted-field escape adds candidate
/// bytes beyond what [`crate::search::find3_near`] can search at once.
const fn earliest(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a < b { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Whether a dialect/whitespace combination requires the general *parser*.
///
/// Kernel eligibility and per-record fallback are separate decisions:
/// [`plain_kernel`] decides up front whether the vectorized kernels may run at
/// all (ruling out `skip_initial_space` and multi-byte separators). When
/// `plain_kernel` allows it, the vectorized *kernel* runs first and either
/// agrees with the dialect or declines the individual record outright, so the
/// general parser handles only the records that actually require it:
///
/// - A trim policy that exempts quoted fields needs the general field parser
///   because that is the one that knows which fields were quoted while it
///   trims. The kernel bails at a quote opening a field, so every field it
///   produces is unquoted and the exemption cannot apply; `Engine::trim_spans`
///   then trims each span by the quoted bit it carries.
/// - [`RecordEnding::CrLf`] agrees with the kernel on every boundary, since
///   both endings search for `\n`. It differs only in requiring the `\r` the
///   other tolerates, which `Engine::validate_crlf` judges after the fact.
/// - An escape style that applies outside quotes -- [`Escape::Mysql`] and
///   [`Escape::Unquoted`] -- does change what the scanner must find, but only
///   in a record containing the escape byte. The kernel tests for one before it
///   commits and declines the record if it finds one, so escaped input reaches
///   the general parser and unescaped input never has to.
/// - A separator longer than one byte cannot use the kernel at all, since the
///   whole scan is built on single-byte matching; [`plain_kernel`] excludes it
///   up front so every record stays on the general parser.
///
/// A non-default [`Nulls`] policy needs neither: it changes only how a field is
/// finalized, which `Engine::mark_null_spans` handles as a pass over the
/// finished record.
const fn needs_general_parsing(dialect: Dialect, trim: Whitespace) -> bool {
    matches!(dialect.record_ending, RecordEnding::CrLf) || dialect.escape.escapes_unquoted() || dialect.multibyte() || trim.exempts_quoted()
}

/// Whether the fast paths may run at all for these settings.
///
/// Both the borrowed kernel and the owned parser gate on this, so it is the
/// single point at which the test suite's oracle knob takes every record away
/// from them and onto the general parser.
///
/// A separator of more than one byte is here rather than in
/// [`needs_general_parsing`] alone because the kernel runs before that gate is
/// consulted: it commits to a record and only declines for the reasons it can
/// detect in the bytes. A multi-byte separator is not one of those reasons,
/// since the kernel would have already split on the lead byte.
fn plain_kernel(options: &ParserSettings) -> bool {
    #[cfg(test)]
    if options.force_general_parser {
        return false;
    }
    !options.skip_initial_space && !options.dialect.multibyte()
}

/// The delimiter of a built-in dialect that differs from [`Dialect::CSV`] only
/// in its delimiter, which the batched kernels have a variant for.
///
/// Comma CSV is not listed: [`FormatKind::Csv`] selects its kernels.
fn kernel_delimiter(dialect: Dialect) -> Option<u8> {
    // #[gamma::skip(collection.reverse_array, reason = "contains tests membership, so reversing these distinct built-in dialects cannot change the selected delimiter")]
    [Dialect::TSV, Dialect::SEMICOLON, Dialect::PIPE]
        .contains(&dialect)
        .then_some(dialect.delimiter)
}

const fn plain_delimiter(dialect: Dialect) -> Option<u8> {
    if dialect.quote == b'"'
        && matches!(dialect.record_ending, RecordEnding::Newline | RecordEnding::CrLf)
        && !dialect.multibyte()
        && matches!(dialect.delimiter, b',' | b'\t' | b';' | b'|')
    {
        Some(dialect.delimiter)
    } else {
        None
    }
}

/// Whether a dialect needs any pass over a record the plain kernel finished.
///
/// Both such passes -- `Engine::mark_null_spans` and `Engine::validate_crlf` --
/// are off for the default dialect, so they share one guard rather than each
/// testing its own setting. That matters only for a runtime-configured format,
/// where each test is a load and a compare the kernel pays per record; a static
/// format folds the whole thing away either way.
const fn needs_record_pass(dialect: Dialect, nulls: Nulls) -> bool {
    !matches!(nulls, Nulls::None) || matches!(dialect.record_ending, RecordEnding::CrLf)
}

/// Whether an unquoted field's raw bytes are this dialect's explicit NULL.
///
/// The fast paths reach this only for *unquoted* fields, which is the whole
/// rule: a quoted field is never NULL, so `"\N"` and `""` stay ordinary
/// values. Callers pass `Nulls::None` for a header record, matching
/// `push_general_unquoted_span`, so a header spelled `\N` stays a name.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "this has to fold to a constant false, or to one comparison, inside the parse kernels"
)]
const fn raw_field_is_null(nulls: Nulls, raw: &[u8]) -> bool {
    match nulls {
        Nulls::None => false,
        Nulls::PostgresCsv => raw.is_empty(),
        Nulls::Mysql => matches!(raw, b"\\N"),
    }
}

/// Pre-size a brand new record from the recent bounded size hint.
///
/// Outlined and marked cold so the reuse fast path stays a single not-taken
/// test in the record reader's hot path.
#[cold]
#[inline(never)]
fn presize_owned(output: &mut RecordStorage, hint: (usize, usize)) {
    let byte_cap = if hint.1 == 0 {
        0
    } else {
        hint.1.saturating_add((hint.1 >> 2).max(16))
    };
    output.reserve_storage(hint.0, byte_cap);
}

/// Decode one `MySQL` text-export backslash escape target byte.
///
/// Matches `write_unquoted_escaped_field`: `0`, `b`, `n`, `r`, `t`, `Z`, and `\\` decode
/// specially; other bytes pass through unchanged.
const fn mysql_unescape_byte(byte: u8) -> u8 {
    match byte {
        b'0' => 0x00,
        b'b' => 0x08,
        b'n' => b'\n',
        b'r' => b'\r',
        b't' => b'\t',
        b'Z' => 0x1A,
        other => other,
    }
}

/// Alternate header spellings per field, parallel to the field names.
///
/// Empty means no field has alternates. See
/// [`CsvDecode::field_aliases`](crate::encoding::CsvDecode::field_aliases).
pub(crate) type FieldAliases = &'static [&'static [&'static str]];

/// The `names × headers` product past which resolving a typed mapping by
/// building a header lookup beats scanning every header once per name.
///
/// A scan costs `names × headers` comparisons; an indexed resolution costs one
/// pass to hash the headers plus one lookup per name, so it wins once a wide
/// type names enough of a wide header. Below the threshold the scan is cheaper
/// than building and probing a map, and it avoids building the reusable header
/// lookup (allocating only the returned mapping vector) — which is why a
/// two-of-a-hundred projection keeps scanning. The constant is where the two
/// costs cross in practice, not a hard rule: correctness is identical either
/// way.
const MAPPING_INDEX_THRESHOLD: usize = 384;

/// Whether resolving `names` against `headers` should build a lookup rather
/// than scan the headers once per name.
///
/// Shared by typed decode and [`FieldProjection`](crate::FieldProjection) so
/// both cross over at the same width.
pub(crate) const fn wide_mapping(names: usize, headers: usize) -> bool {
    // The setup sweep found scanning cheaper for three names at 100 and
    // 200 columns, even though building the lookup wins for four at 100.
    let threshold = if names == 3 { 1_024 } else { MAPPING_INDEX_THRESHOLD };
    names > 2 && names.saturating_mul(headers) > threshold
}

/// Resolve each named field to its source column by scanning the header once
/// per name.
///
/// Linear in `names × headers`, avoiding the header-lookup build (allocating
/// only the returned mapping vector), and the right choice for the common case
/// of a narrow type or a sparse projection. Wide types resolve
/// through [`resolve_decode_mapping_indexed`] instead, which shares this
/// function's duplicate, alias, missing-column, and ambiguity semantics
/// exactly.
pub(in crate::engine) fn resolve_decode_mapping(
    headers: &ByteRecord,
    names: &[&'static str],
    aliases: FieldAliases,
) -> Result<Vec<usize>, Error> {
    let mut mapping = Vec::with_capacity(names.len());
    for (target, name) in names.iter().enumerate() {
        let alternates = aliases.get(target).copied().unwrap_or(&[]);
        let mut matches = headers.iter().enumerate().filter_map(|(index, header)| {
            let matched = header == name.as_bytes() || alternates.iter().any(|alias| header == alias.as_bytes());
            matched.then_some(index)
        });
        let Some(source) = matches.next() else {
            return Err(Error::field(ErrorKind::MissingHeader, target, Some(name)));
        };
        if matches.next().is_some() {
            return Err(Error::field(ErrorKind::DuplicateHeader, target, Some(name)));
        }
        mapping.push(source);
    }
    Ok(mapping)
}

/// Resolve named fields through a prebuilt header lookup.
///
/// Used for wide types where scanning every header per name is quadratic.
/// The result is identical to [`resolve_decode_mapping`] on the same inputs:
///
/// * a name matched by no column is a missing-column error,
/// * a name (or the union of a name and its aliases) matched by two or more
///   distinct columns is an ambiguity error, and
/// * the single matching column is the lowest-numbered one, which is what the
///   scan's first-match rule also yields.
///
/// The lookup already reports every column carrying a name, so a duplicate
/// header surfaces as two distinct columns and is rejected exactly as the scan
/// rejects it. A column can only appear under one header value, so the only way
/// the same column is seen twice is a name that equals one of its own aliases;
/// comparing each column against the first one found folds that repeat away
/// without treating it as a second match.
pub(in crate::engine) fn resolve_decode_mapping_indexed(
    headers: &ByteRecord,
    lookup: &HeaderLookup,
    names: &[&'static str],
    aliases: FieldAliases,
) -> Result<Vec<usize>, Error> {
    let mut mapping = Vec::with_capacity(names.len());
    for (target, name) in names.iter().enumerate() {
        let alternates = aliases.get(target).copied().unwrap_or(&[]);
        let mut source: Option<usize> = None;
        let mut ambiguous = false;
        for query in iter::once(name.as_bytes()).chain(alternates.iter().map(|alias| alias.as_bytes())) {
            for &column in lookup.get(headers, query) {
                match source {
                    None => source = Some(column),
                    Some(first) if first == column => {}
                    Some(_) => ambiguous = true,
                }
            }
        }
        match source {
            Some(column) if !ambiguous => mapping.push(column),
            Some(_) => return Err(Error::field(ErrorKind::DuplicateHeader, target, Some(name))),
            None => return Err(Error::field(ErrorKind::MissingHeader, target, Some(name))),
        }
    }
    Ok(mapping)
}

type SliceOwnedParser = fn(&[u8], &mut RecordStorage) -> Option<usize>;

/// Parses a record's leading quoted fields, reporting `Break(consumed)` when
/// the record ended or `Continue(offset)` for a resumable prefix.
type SliceQuotedPrefixParser = fn(&[u8], &mut RecordStorage) -> Option<ControlFlow<usize, usize>>;

/// Parses a record's unquoted head and the quoted field that follows it,
/// reporting `Break(consumed)` when the record ended or `Continue(offset)` for
/// a resumable prefix.
///
/// The counterpart to [`SliceQuotedPrefixParser`] for a record whose first
/// byte is not a quote: it reads the plain prefix and the interior quoted
/// field the kernel bailed on, then hands the plain tail back.
type SliceInteriorPrefixParser = fn(&[u8], &mut RecordStorage) -> Option<ControlFlow<usize, usize>>;

/// Sentinel for an unset cursor offset.
///
/// No record can start here, so it also stands in for "not positioned" and
/// "not fully parsed", avoiding nested `Option`s on the hot `advance` path.
const NO_OFFSET: usize = usize::MAX;

/// What positioning a cursor on a window found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Advance {
    /// A record is positioned and can be borrowed.
    Record,
    /// The window holds no whole record; it must grow or end.
    NeedMore,
    /// The input is exhausted.
    Done,
}

/// Cursor fields restored when a record needs a wider window.
#[derive(Clone, Copy, Debug)]
struct CursorState {
    location: usize,
    folded_upto: usize,
    folded_lines: u64,
    record_index: u64,
    expected_fields: Option<usize>,
    headers_initialized: bool,
    cursor_start: usize,
    cursor_end: usize,
    cursor_index: u64,
    failed: bool,
}

/// The smaller subset of [`CursorState`] a chunked rewind must restore.
///
/// A chunked rewind always happens with the cursor already anchored on the
/// record being retried, so the cursor fields need no snapshot at all:
/// clearing them says "no positioned record", which is exactly the truth
/// after a rewind. `folded_upto` follows from the restored `location`, and
/// `failed` is provably clear on every path that rewinds. Blocking-I/O parsers
/// rewind from places that can still hold a live cursor, so they keep the
/// full [`CursorState`].
#[derive(Clone, Copy)]
struct ChunkCursorState {
    location: usize,
    record_index: u64,
    folded_lines: u64,
    expected_fields: Option<usize>,
    headers_initialized: bool,
}

/// A resumable checkpoint for the boundary pre-scan that skips re-parsing an
/// incomplete record's prefix each time a chunk or short read widens the
/// window.
///
/// A record delivered in tiny pieces is otherwise re-parsed from its start on
/// every growth, which is quadratic in the record length. Instead, the engine
/// scans just far enough to prove the window still holds no whole record and
/// remembers where it stopped, so the next, wider window resumes from there.
/// The scan is a strict shortcut: it only ever decides "provably no record
/// yet", and every record that can complete still goes through the unchanged
/// full parse.
///
/// The checkpoint is keyed on the record it describes: [`Self::record_start`]
/// is the window offset the record begins at, and a mismatch means the
/// checkpoint is stale and a fresh scan must start. [`NO_OFFSET`] marks it
/// unset. It is cold state, untouched on the hot path where a record completes
/// inside the window it first appears in.
#[derive(Clone, Copy, Debug)]
struct ResumeState {
    /// Window offset the checkpointed record starts at, or [`NO_OFFSET`].
    record_start: usize,
    /// Offset the boundary scan has already examined up to.
    scanned_to: usize,
    /// Offset the field currently being scanned starts at.
    field_start: usize,
    /// Whether the scan stopped inside a quoted field.
    in_quotes: bool,
    /// Whether this checkpoint scans an ignored comment rather than data.
    ignored: bool,
    /// Two full parses have reached this record's window boundary.
    retry_scan: bool,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StreamingWork {
    pub(crate) parse_attempts: usize,
    pub(crate) parse_bytes: usize,
    pub(crate) resume_bytes: usize,
    pub(crate) quoted_probes: usize,
}

/// Lifecycle state of the lazily boxed Serde header cache.
///
/// Keeping readiness and cache ownership in one state ensures `Ready` always
/// carries a synchronized [`StructCache`] while retaining any previously boxed
/// allocation across invalidations (`Stale`). On the Serde hot path, a single
/// discriminant check determines both that headers are established and that the
/// cache reflects them.
#[cfg(any(test, feature = "serde"))]
#[derive(Debug)]
enum SerdeCacheState {
    Uninitialized,
    Stale(Box<StructCache>),
    Ready(Box<StructCache>),
}

#[cfg(any(test, feature = "serde"))]
impl SerdeCacheState {
    #[inline]
    const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    #[inline]
    fn ready(&self) -> Option<&StructCache> {
        match self {
            Self::Ready(cache) => Some(cache),
            Self::Uninitialized | Self::Stale(_) => None,
        }
    }

    #[inline]
    fn invalidate(&mut self) {
        *self = match mem::replace(self, Self::Uninitialized) {
            Self::Uninitialized => Self::Uninitialized,
            Self::Stale(cache) | Self::Ready(cache) => Self::Stale(cache),
        };
    }

    fn sync(&mut self, headers: Option<&ByteRecord>) {
        let mut cache = match mem::replace(self, Self::Uninitialized) {
            Self::Uninitialized => Box::new(StructCache::new()),
            Self::Stale(cache) | Self::Ready(cache) => cache,
        };
        cache.sync(headers);
        *self = Self::Ready(cache);
    }

    fn reset(&mut self) {
        match self {
            Self::Uninitialized => {}
            Self::Stale(cache) | Self::Ready(cache) => {
                cache.reset();
                self.invalidate();
            }
        }
    }
}

impl ResumeState {
    /// An unset checkpoint that keys to no record.
    const fn new() -> Self {
        Self {
            record_start: NO_OFFSET,
            scanned_to: NO_OFFSET,
            field_start: NO_OFFSET,
            in_quotes: false,
            ignored: false,
            retry_scan: false,
        }
    }

    /// A checkpoint positioned at the start of `record_start`, before any of
    /// the record has been scanned.
    const fn fresh(record_start: usize) -> Self {
        Self {
            record_start,
            scanned_to: record_start,
            field_start: record_start,
            in_quotes: false,
            ignored: false,
            retry_scan: false,
        }
    }

    /// A checkpoint inside an ignored comment line.
    const fn ignored(record_start: usize, scanned_to: usize) -> Self {
        Self {
            record_start,
            scanned_to,
            field_start: record_start,
            in_quotes: false,
            ignored: true,
            retry_scan: false,
        }
    }
}

/// Whether an error only reflects the window ending.
///
/// Either an unterminated quoted field, which a wider window can terminate, or
/// any error located close enough to the window edge that a wider window could
/// still change the verdict — which covers the one-byte-short `\r\n` case and
/// also a definite syntax error that happens to land there. Deferring a
/// definite error is still correct: it is not discarded, and re-parsing the
/// wider window raises the identical error at the identical location, because
/// the bytes before the edge are unchanged.
///
/// `lookahead` is how many bytes from the offending byte onward the verdict
/// can depend on. One byte for a single-byte dialect; a multi-byte delimiter or
/// record ending needs its whole separator, because a byte that opens one is
/// only an error once the bytes that would complete it have arrived and turned
/// out not to.
fn truncated_by_window(error: &Error, window_len: usize, lookahead: usize) -> bool {
    error.kind() == ErrorKind::UnterminatedQuotedField || error.location().byte.saturating_add(lookahead) >= window_len
}

/// Reports that a view was called without a current record.
///
/// Public callers cannot reach this, so it is excluded from coverage.
#[cold]
#[expect(
    clippy::panic,
    reason = "using a view off a record is a caller bug with no sensible value to return"
)]
fn not_positioned() -> ! {
    panic!(
        "no current record: internal positioning invariant violated \
         (views are only valid while positioned on a record)"
    );
}

/// The window-scanning engine shared by every parser.
///
/// Parsers keep the input window outside the engine so owned bytes and parser
/// state can live in separate fields.
///
/// The struct is 592 bytes with `serde` and 480 without, with roughly 256 bytes
/// of cold setup and cache state. Field reordering changes estimated cycles by
/// less than `0.02%`, and 256 bytes of dead padding costs only `0.03%`, both within
/// control-benchmark drift. One engine remains resident per parser, so moving
/// cold state behind an indirection adds header and Serde costs without helping
/// the record hot path.
#[expect(
    clippy::struct_excessive_bools,
    reason = "cached parser-policy flags avoid repeated work in record hot paths"
)]
pub(crate) struct Engine {
    location: usize,
    line_base: u64,
    line_origin: usize,
    folded_upto: usize,
    folded_lines: u64,
    record_index: u64,
    dialect: Dialect,
    speculative_window: bool,
    format_kind: FormatKind,
    limits: Limits,
    field_count: FieldCount,
    expected_fields: Option<usize>,
    /// Whether the first input record is still to be consumed as headers.
    ///
    /// This is the whole of the header policy the engine needs. `Headers` is
    /// the caller's vocabulary and carries a `ByteRecord` for the provided
    /// case, but construction resolves that variant away — the record moves to
    /// `header_record` and the policy becomes `None` — so the engine only ever
    /// distinguishes "consume the first record" from "do not". Storing the
    /// enum here cost 80 bytes to hold one bit.
    consume_first_record: bool,
    header_record: Option<ByteRecord>,
    header_lookup: HeaderLookup,
    /// Whether `header_lookup` reflects the current `header_record`.
    ///
    /// The lookup is built on demand rather than when the headers change,
    /// because neither the Serde path nor typed decoding of a narrow type reads
    /// it — both resolve their columns against the header record directly.
    /// Parsing a file into such a struct therefore never builds it at all.
    header_lookup_ready: bool,
    typed_mapping: Option<(&'static [&'static str], FieldAliases, TypedMapping)>,
    /// The column a `ColumnKind::Name` predicate last resolved to, beside the name
    /// it was resolved for.
    ///
    /// Keyed by the name's bytes rather than its address, because a predicate
    /// is borrowed for the call and a later one can reuse a dropped one's
    /// allocation. Only a hit is remembered: a name that resolves to nothing
    /// ends the run anyway, and on the push path a miss can also mean the
    /// headers have not arrived yet, which must stay retryable.
    filter_column: Option<(Vec<u8>, usize)>,
    /// Cached header names for the Serde path, bundled with synchronization
    /// readiness.
    ///
    /// Lazily boxed on the first Serde call so non-Serde engines avoid both the
    /// inline footprint and construction cost. Syncing the cache validates
    /// every header name as UTF-8 and copies it to the heap, so deferral keeps
    /// non-Serde header setup free while `Ready` subsumes `headers_initialized`
    /// into a single check on the Serde path.
    #[cfg(any(test, feature = "serde"))]
    serde_cache: SerdeCacheState,
    headers_initialized: bool,
    trim: Whitespace,
    blank_records: BlankRecords,
    syntax: Syntax,
    skip_initial_space: bool,
    nulls: Nulls,
    general_parsing: bool,
    #[cfg(test)]
    force_general_parser: bool,
    plain_kernel: bool,
    batched_plain: bool,
    batched_plain_unchecked: bool,
    general_plain_fast: bool,
    /// Whether positioned owned reads may take the direct-commit AVX2/CLMUL
    /// fast path (includes `BlankRecords::Skip` and comment-skipping dialects
    /// once `advance` has already positioned past ignored records).
    positioned_owned_fast: bool,
    #[cfg(target_arch = "x86_64")]
    owned_quoted_clmul: Option<record::OwnedQuotedClmulToken>,
    /// Whether the borrowed AVX2/CLMUL kernels may run even though
    /// `owned_parser` is `None` (specifically `Nulls::PostgresCsv` on named
    /// double-quote dialects under default limits).
    borrowed_fast_nulls: bool,
    windowed: bool,
    #[cfg_attr(
        not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        )),
        expect(dead_code, reason = "only x86_64 and little-endian NEON parser paths use structural masks")
    )]
    plain_mask_cache: PlainMaskCache,
    /// The delimiter of a non-comma dialect the batched kernels are built for.
    kernel_delimiter: Option<u8>,
    #[cfg_attr(
        not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        )),
        expect(
            dead_code,
            reason = "plain delimiter cache is read only by x86_64 and little-endian NEON fast paths"
        )
    )]
    plain_delimiter: Option<u8>,
    record_pass: bool,
    /// Whether some records are passed over rather than reported, which is the
    /// only reason to walk ahead of a record before parsing it.
    skips_records: bool,
    spans: SpanStorage,
    owned_parser: Option<SliceOwnedParser>,

    /// Parses a leading-quoted record's quoted head so the vectorized kernel
    /// can take the unquoted tail; see `Engine::quoted_prefix_parser_for` for
    /// dialect eligibility.
    quoted_prefix_parser: Option<SliceQuotedPrefixParser>,

    /// Active parser for a predicted interior-quoted record. It starts as the
    /// prefix handoff and switches to the whole-record multi-quote parser when
    /// a row proves it has several separated quote runs.
    interior_prefix_parser: Option<SliceInteriorPrefixParser>,
    /// Prefix handoff restored whenever the structural route re-tests a run.
    interior_handoff_parser: Option<SliceInteriorPrefixParser>,
    /// Whole-record parser selected for repeated multi-quote rows.
    multi_quote_parser: Option<SliceInteriorPrefixParser>,
    /// How many more records may skip the structural attempt on the owned path.
    ///
    /// A record whose *first* byte is not a quote but which contains one later
    /// stands up a structural scanner, consumes the short prefix ahead of the
    /// quote, and then bails to the scalar parser -- paying for a scan sized to
    /// amortize over a whole record and getting a few bytes of it. Since files
    /// are overwhelmingly uniform in shape, the previous record predicts this.
    ///
    /// This counts down so the prediction re-tests itself: at zero the next
    /// record takes the structural route regardless, which reports the truth
    /// for free -- it bails if a quote is there and succeeds if it is not.
    interior_quotes: u8,
    /// How many more records skip the plain attempt on the borrowed path.
    ///
    /// The borrowed counterpart of `interior_quotes`: a record the
    /// quote-aware kernel read with a quote in it predicts that the next few
    /// hold one too, so they skip the plain attempt. Each quote-free record
    /// counts down until the plain kernel is tried again.
    #[cfg_attr(
        not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        )),
        expect(
            dead_code,
            reason = "borrowed quote prediction is read only by x86_64 and little-endian NEON fast paths"
        )
    )]
    borrowed_quotes: u8,
    #[cfg_attr(
        all(
            not(test),
            not(any(
                target_arch = "x86",
                target_arch = "x86_64",
                all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
            ))
        ),
        expect(
            dead_code,
            reason = "only the x86 and little-endian NEON ASCII structural kernels read this prediction"
        )
    )]
    ascii_structural_backoff: u8,
    #[cfg_attr(
        all(
            not(test),
            not(any(
                target_arch = "x86",
                target_arch = "x86_64",
                all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
            ))
        ),
        expect(
            dead_code,
            reason = "only the x86 and little-endian NEON ASCII structural kernels read this prediction"
        )
    )]
    ascii_structural_succeeded: bool,
    /// Records left to walk before the filter scan is probed again.
    filter_backoff: u32,
    /// Adaptive `(fields, bytes)` capacity estimate for fresh owned records.
    ///
    /// Only initially unallocated output records update this estimate, and
    /// oversized estimates can shrink toward smaller subsequent records; see
    /// `framing::update_owned_hint` for the update threshold.
    owned_hint: (usize, usize),
    /// The record `advance` positioned on, and how far it has been parsed.
    cursor_start: usize,
    cursor_index: u64,
    cursor_end: usize,
    /// Resumable checkpoint for the incomplete-record boundary pre-scan.
    ///
    /// Cold state: it is only consulted and written on the streaming paths
    /// when a record does not fit the current window, never on the hot path
    /// where a record completes inside the window it first appears in.
    resume: ResumeState,
    #[cfg(test)]
    pub(crate) streaming_work: StreamingWork,
    pub(crate) failed: bool,
    terminated: bool,
    /// Record parsed straight into owned form by a window advance.
    ///
    /// Staging lets owned readers swap the record out instead of copying spans.
    /// It stays boxed and lazy so slice parsers allocate nothing and `Engine`
    /// stays one pointer wider rather than a whole [`ByteRecord`] wider. That
    /// is a size bound, not a layout one: `Engine` is `repr(Rust)`, so field
    /// order and any resulting cache-line grouping are the compiler's to
    /// choose and nothing here constrains them.
    staged_record: Option<Box<ByteRecord>>,
    /// Whether [`Self::staged_record`] holds the record the cursor is on.
    staged_valid: bool,
    /// Whether the last streamed reader wanted owned form.
    ///
    /// Window parsers speculate from the previous record; a wrong guess only
    /// re-parses one record.
    staged_form_owned: bool,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("location", &self.location)
            .field("record_index", &self.record_index)
            .field("dialect", &self.dialect)
            .field("format_kind", &self.format_kind)
            .field("limits", &self.limits)
            .field("field_count", &self.field_count)
            .field("expected_fields", &self.expected_fields)
            .field("headers_initialized", &self.headers_initialized)
            .field("has_headers", &self.header_record.is_some())
            .field("spans_len", &self.spans.len())
            .field("scratch_len", &self.spans.scratch_len())
            .field("has_filter_column", &self.filter_column.is_some())
            .field("staged_valid", &self.staged_valid)
            .field("failed", &self.failed)
            .field("terminated", &self.terminated)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod engine_tests {
    use core::iter;

    #[cfg(test)]
    use super::plain_kernel;
    use super::{
        Engine, ErrorKind, HeaderLookup, Literal, RecordStorage, append_owned_segment, physical_line, presize_owned,
        resolve_decode_mapping_indexed, skip_literal,
    };
    use crate::ByteRecord;
    #[cfg(any(test, feature = "std"))]
    use crate::config::Headers;
    #[cfg(any(test, feature = "multibyte"))]
    use crate::config::Tail;
    use crate::config::{BlankRecords, Dialect, Escape, Limits, ParserSettings, RecordEnding};
    use crate::filter::Predicate;
    #[cfg(any(test, feature = "std"))]
    use crate::format::Dynamic;

    /// `line_origin` is window-relative, so dropping a prefix must shift it
    /// with the other window-relative offsets.
    #[test]
    fn dropping_a_window_prefix_keeps_a_seeked_line_count_exact() {
        let input = b"a\nb\nc\nd\ne\n";
        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);

        // Seek onto the fourth line, then drop the first six bytes.
        let mut core = Engine::from_config(input, settings.clone());
        core.seek_to(6, 4, 3);
        assert_eq!(core.location(input).line, 4);

        let mut shifted = Engine::from_config(input, settings);
        shifted.seek_to(6, 4, 3);
        shifted.shift_window(input, 6);
        assert_eq!(
            shifted.location(&input[6..]).line,
            4,
            "dropping the prefix ahead of the seek point changed the line",
        );
    }

    /// `ByteReader`/`IoReader` keep their `failed` flag in lock-step
    /// with the engine, so this defense-in-depth guard is exercised directly.
    #[cfg(any(test, feature = "std"))]
    #[test]
    fn try_advance_window_reports_a_poisoned_engine() {
        let input = b"a,b\n";
        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        let mut core = Engine::from_config_windowed(input, settings);
        core.failed = true;

        let error = core
            .try_advance_window::<Dynamic>(input)
            .expect_err("a poisoned engine must not advance");
        assert_eq!(error.kind(), ErrorKind::ParserFailed);
    }

    /// `advance_window_eagerly` shares the same poisoned-engine guard, but
    /// public wrappers keep their `failed` flag in lock-step with the engine.
    #[cfg(any(test, feature = "std"))]
    #[test]
    fn advance_window_eagerly_reports_a_poisoned_engine_at_eof() {
        let input = b"a,b\n";
        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        let mut core = Engine::from_config_windowed(input, settings);
        core.failed = true;

        let error = core
            .advance_window_eagerly::<Dynamic>(input, true)
            .expect_err("a poisoned engine must not advance");
        assert_eq!(error.kind(), ErrorKind::ParserFailed);
    }

    /// `advance_window_eagerly` resolves headers itself at EOF, a path public
    /// streaming wrappers do not reach before their own lazy header setup.
    #[cfg(any(test, feature = "std"))]
    #[test]
    fn advance_window_eagerly_resolves_headers_at_eof() {
        let input = b"left,right\n1,2\n";
        let settings = ParserSettings::headed(Dialect::default(), Limits::DEFAULT);
        assert_eq!(settings.headers, Headers::FirstRecord);
        let mut core = Engine::from_config_windowed(input, settings);

        let advance = core
            .advance_window_eagerly::<Dynamic>(input, true)
            .expect("headers resolve and the first data record is positioned");
        assert!(
            matches!(advance, super::Advance::Record),
            "the first data record should be reported once headers resolve"
        );
    }

    /// Production callers never pass an empty dropped span, so this guard is
    /// exercised directly.
    #[test]
    fn shift_window_is_a_no_op_for_an_empty_dropped_span() {
        let input = b"a,b\nc,d\n";
        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        let mut core = Engine::from_config(input, settings);
        let before = core.location(input);

        core.shift_window(input, 0);

        assert_eq!(core.location(input), before, "shifting by nothing must not move the cursor");
    }

    #[test]
    fn filter_skip_literal_requires_every_soundness_precondition() {
        let predicate = Predicate::equals(0, "needle");
        let csv = Dialect::default();
        assert_eq!(
            skip_literal(csv, BlankRecords::Preserve, &predicate).map(Literal::as_bytes),
            Some(&b"needle"[..])
        );

        let mut commented = csv;
        commented.comment = Some(b'#');
        assert!(skip_literal(commented, BlankRecords::Preserve, &predicate).is_none());
        assert!(skip_literal(csv, BlankRecords::Skip, &predicate).is_none());

        let mut escaped = csv;
        escaped.escape = Escape::Backslash(b'\\');
        assert!(skip_literal(escaped, BlankRecords::Preserve, &predicate).is_none());

        let mut crlf = csv;
        crlf.record_ending = RecordEnding::CrLf;
        assert!(skip_literal(crlf, BlankRecords::Preserve, &predicate).is_none());

        #[cfg(any(test, feature = "multibyte"))]
        {
            let mut multibyte = csv;
            multibyte.delimiter_tail = Tail::of(b",:");
            assert!(skip_literal(multibyte, BlankRecords::Preserve, &predicate).is_none());
        }
    }

    #[test]
    fn physical_lines_exclude_the_byte_at_the_reported_offset() {
        let input = b"a\nb\n";
        assert_eq!(physical_line(input, 1, 0, 1), 1);
        assert_eq!(physical_line(input, 1, 0, 2), 2);
        assert_eq!(physical_line(input, 7, 2, 1), 7);
    }

    #[test]
    fn owned_segments_preserve_empty_single_and_multi_byte_appends() {
        let mut storage = RecordStorage::new();
        storage.extend_bytes(b"seed");

        append_owned_segment(&mut storage, b"");
        assert_eq!(storage.bytes(), b"seed");
        append_owned_segment(&mut storage, b"x");
        assert_eq!(storage.bytes(), b"seedx");
        append_owned_segment(&mut storage, b"yz");
        assert_eq!(storage.bytes(), b"seedxyz");
    }

    #[test]
    fn owned_record_presizing_reserves_both_storage_dimensions() {
        let mut storage = RecordStorage::new();
        presize_owned(&mut storage, (7, 19));
        assert!(storage.field_capacity() >= 7);
        assert!(storage.byte_capacity() >= 19);
    }

    #[cfg(test)]
    #[test]
    fn forcing_the_general_parser_disables_the_plain_kernel() {
        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        assert!(plain_kernel(&settings));
        settings.force_general_parser = true;
        assert!(!plain_kernel(&settings));
    }

    #[test]
    fn indexed_mapping_errors_retain_the_target_field_name() {
        let headers: ByteRecord = iter::once(b"present".as_slice()).collect();
        let mut lookup = HeaderLookup::default();
        lookup.rebuild(&headers);

        let error = resolve_decode_mapping_indexed(&headers, &lookup, &["missing"], &[]).expect_err("a missing indexed header must error");
        assert_eq!(error.kind(), ErrorKind::MissingHeader);
        assert_eq!(error.location().field, 0);
        assert_eq!(error.field_name(), Some("missing"));
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn serde_cache_state_tracks_readiness_and_reuses_stale_allocation() {
        let mut state = super::SerdeCacheState::Uninitialized;
        assert!(!state.is_ready());
        assert!(state.ready().is_none());
        state.invalidate();
        assert!(!state.is_ready());
        state.reset();
        assert!(!state.is_ready());

        let headers: ByteRecord = iter::once(b"col".as_slice()).collect();
        state.sync(Some(&headers));
        assert!(state.is_ready());
        let first_ptr = core::ptr::from_ref(state.ready().expect("ready cache present"));

        state.invalidate();
        assert!(!state.is_ready());
        assert!(state.ready().is_none());
        state.invalidate();
        assert!(!state.is_ready());

        state.sync(Some(&headers));
        assert!(state.is_ready());
        let second_ptr = core::ptr::from_ref(state.ready().expect("resynced cache present"));
        assert_eq!(first_ptr, second_ptr);

        state.sync(None);
        assert!(state.is_ready());
        state.reset();
        assert!(!state.is_ready());
    }

    #[test]
    fn engine_debug_summarizes_state_without_raw_payloads() {
        let input = b"SECRET_HEADER_XYZ,col2\n\"SECRET_SCRATCH\"\"XYZ\",SECRET_FIELD_XYZ\n";
        let settings = ParserSettings::headed(Dialect::default(), Limits::DEFAULT);
        let mut engine = Engine::from_config(input, settings);
        assert!(engine.advance::<crate::format::Csv>(input).expect("advance record"));
        let _ = engine.record::<crate::format::Csv>(input).expect("decode record");
        engine.filter_column = Some((b"SECRET_FILTER_COL".to_vec(), 0));

        let rendered = format!("{engine:?}");
        assert!(rendered.contains("Engine"), "{rendered}");
        assert!(rendered.contains("has_headers: true"), "{rendered}");
        assert!(rendered.contains("has_filter_column: true"), "{rendered}");
        assert!(rendered.contains("spans_len: 2"), "{rendered}");
        assert!(!rendered.contains("SECRET_HEADER_XYZ"), "{rendered}");
        assert!(!rendered.contains("SECRET_SCRATCH"), "{rendered}");
        assert!(!rendered.contains("SECRET_FIELD_XYZ"), "{rendered}");
        assert!(!rendered.contains("SECRET_FILTER_COL"), "{rendered}");
        assert!(!rendered.contains("83, 69, 67"), "{rendered}");
    }
}
