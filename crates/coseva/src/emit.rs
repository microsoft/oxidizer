// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Quoting, escaping and record framing shared by the three emitters.
//!
//! The emitters themselves live beside the parsers at the crate root; this
//! module holds only the byte-level machinery they have in common.

#[cfg(not(any(test, feature = "std")))]
use alloc::vec::Vec;
use core::marker::PhantomData;
use core::str;

#[cfg(any(test, feature = "index"))]
use coseva_unsafe::bytes::append_counted;
use coseva_unsafe::bytes::{
    append_csv_field, append_csv_field_prefixed, append_csv_record, append_prefixed, append_quoted_double, append_quoted_escape,
    append_short, append_unquoted_escaped, needs_csv_quotes_fast,
};

use crate::config::{Dialect, Escape, FieldCount, FormatOptions, Nulls, Quoting, RecordEnding};
use crate::encoding::{EncodeVisitor, RenderedScalar};
use crate::format::CsvFormat;
#[cfg(any(test, feature = "index"))]
use crate::search::count1;
use crate::search::{contains_any3, contains_any4, find1, find2};
use crate::{Error, ErrorKind, Location};
#[cfg(test)]
const BYTE_ONES: u64 = u64::MAX / u8::MAX as u64;
#[cfg(test)]
const BYTE_HIGHS: u64 = BYTE_ONES << 7;

/// Field width at which the quoting scan switches from words to SIMD blocks.
///
/// One SIMD block is 32 bytes, and `find` falls back to a byte-at-a-time scan
/// below that width, so handing it a shorter field would lose to the
/// word-at-a-time loop that covers eight bytes per iteration.
///
/// This is not a tuning constant with a crossover to be searched for. The sweep
/// in `benches/needs_quotes.rs` prices both arms at every width and finds a
/// discontinuity rather than a crossing: the block scan is 1.3-2.1 times dearer
/// than the word loop at every width below 32, and 2.2-2.7 times cheaper the
/// moment the width reaches 32. The value is therefore fixed by the block
/// width.
#[cfg(test)]
const SIMD_QUOTING_SCAN_BYTES: usize = 32;

/// Maximum speculative initial byte reservation derived from a field
/// iterator's `size_hint` lower bound when emitting the first CSV record.
const MAX_SPECULATIVE_RECORD_RESERVE_BYTES: usize = 4_096;

/// Whitespace at a field's edges that the matching parser strips, so the
/// writer must quote it to keep it.
///
/// Only the dialect an emitter writes with, from [`write_dialect`], carries a
/// variant other than [`Padding::Kept`]. Parsers never read it, so it changes
/// neither parsing nor format equality.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Padding {
    /// The parser keeps every byte of a field.
    Kept,
    /// The parser skips spaces after a delimiter, so a field after the first
    /// cannot start with an unquoted space.
    LeadingSpace,
    /// The parser trims ASCII whitespace from both ends of unquoted fields.
    Trimmed,
}

/// The dialect an emitter writes `format` with.
///
/// This is `format.dialect`, told which edge whitespace the parser strips from
/// unquoted fields. A format that also trims quoted fields gets no
/// [`Padding::Trimmed`], since no quoting keeps that whitespace.
pub(crate) const fn write_dialect(format: FormatOptions) -> Dialect {
    let padding = if format.trim.exempts_quoted() {
        Padding::Trimmed
    } else if format.skip_initial_space {
        Padding::LeadingSpace
    } else {
        Padding::Kept
    };
    Dialect { padding, ..format.dialect }
}

/// Whether the parser would strip whitespace from an edge of `field`.
#[inline]
fn loses_padding(padding: Padding, field: &[u8], is_first: bool) -> bool {
    match padding {
        Padding::Kept => false,
        Padding::LeadingSpace => !is_first && field.first() == Some(&b' '),
        Padding::Trimmed => field.first().is_some_and(u8::is_ascii_whitespace) || field.last().is_some_and(u8::is_ascii_whitespace),
    }
}

#[cfg(any(test, feature = "serde"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SerdeHeaderState {
    Pending,
    Written,
    Disabled,
}

#[cfg(test)]
const fn repeated_byte(byte: u8) -> u64 {
    BYTE_ONES * byte as u64
}

#[cfg(test)]
const fn zero_byte_mask(word: u64) -> u64 {
    word.wrapping_sub(BYTE_ONES) & !word & BYTE_HIGHS
}

/// A growable byte buffer that encoded fields are appended to.
///
/// The counted implementation tracks line feeds during index generation.
pub(crate) trait ByteSink {
    fn len(&self) -> usize;
    fn reserve(&mut self, additional: usize);
    fn push(&mut self, byte: u8);
    fn extend(&mut self, bytes: &[u8]);
    /// Append `bytes` that the caller guarantees contain no `b'\n'` byte.
    ///
    /// Sinks that count line feeds (such as `CountedSink`) rely on this
    /// contract to skip scanning `bytes` for newlines.
    fn extend_no_newlines(&mut self, bytes: &[u8]) {
        self.extend(bytes);
    }
    /// Append `prefix` followed by `bytes` that the caller guarantees contain
    /// no `b'\n'` byte.
    ///
    /// Newline-counting sinks check `prefix` for `b'\n'` and skip scanning
    /// `bytes`.
    fn extend_prefixed_no_newlines(&mut self, prefix: u8, bytes: &[u8]) {
        self.push(prefix);
        self.extend_no_newlines(bytes);
    }
    fn extend_short(&mut self, bytes: &[u8]) {
        self.extend(bytes);
    }
    fn extend_prefixed_short(&mut self, prefix: u8, bytes: &[u8]) {
        self.push(prefix);
        self.extend(bytes);
    }
    fn write_unquoted_escaped(&mut self, dialect: Dialect, escape: u8, field: &[u8], escape_cr: bool, mysql: bool) {
        let mut start = 0;
        for (index, &byte) in field.iter().enumerate() {
            let escaped = match byte {
                0 if mysql => Some(b'0'),
                b'\x08' if mysql => Some(b'b'),
                b'\n' if mysql => Some(b'n'),
                b'\r' if mysql => Some(b'r'),
                b'\t' if mysql => Some(b't'),
                b'\x1A' if mysql => Some(b'Z'),
                _ if byte == escape => Some(escape),
                _ if byte == dialect.delimiter
                    || byte == dialect.record_ending.byte()
                    || byte == dialect.quote
                    || (escape_cr && byte == b'\r') =>
                {
                    Some(byte)
                }
                _ => None,
            };
            if let Some(escaped) = escaped {
                self.extend(&field[start..index]);
                self.extend(&[escape, escaped]);
                start = index + 1;
            }
        }
        self.extend(&field[start..]);
    }
    fn write_csv_necessary(&mut self, field: &[u8], is_first: bool) {
        if needs_csv_quotes(field, is_first) {
            self.write_quoted_double(b'"', field);
        } else {
            self.extend_no_newlines(field);
        }
    }
    fn write_csv_necessary_prefixed(&mut self, prefix: u8, field: &[u8]) {
        if needs_csv_quotes(field, false) {
            self.push(prefix);
            self.write_quoted_double(b'"', field);
        } else {
            self.extend_prefixed_no_newlines(prefix, field);
        }
    }
    fn write_quoted_double(&mut self, quote: u8, field: &[u8]) {
        self.push(quote);
        let mut remaining = field;
        while let Some(at) = find1(quote, remaining) {
            self.extend(&remaining[..at]);
            self.extend(&[quote, quote]);
            // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, literal.int_decrement, stmt.delete_assign, tag = "outofmem", reason = "skipping slice advance or stepping backward re-matches the same quote byte forever and exhausts memory")]
            remaining = &remaining[at + 1..];
        }
        self.extend(remaining);
        self.push(quote);
    }
    fn write_quoted_escape(&mut self, quote: u8, escape: u8, field: &[u8]) {
        self.push(quote);
        let mut remaining = field;
        while let Some(at) = find2(quote, escape, remaining) {
            self.extend(&remaining[..at]);
            self.extend(&[escape, remaining[at]]);
            remaining = &remaining[at + 1..];
        }
        self.extend(remaining);
        self.push(quote);
    }
    fn truncate(&mut self, len: usize);
}

// The basic `len`, `push`, `extend`, `extend_no_newlines`,
// `extend_prefixed_no_newlines`, and `truncate` methods intentionally carry no
// `#[inline]`. Under fat LTO the hint raises the cost of typed encoding by
// more than a tenth; `docs/PERF.md` shows what a build without LTO pays
// instead.
impl ByteSink for Vec<u8> {
    fn len(&self) -> usize {
        self.len()
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.reserve(additional);
    }

    fn push(&mut self, byte: u8) {
        self.push(byte);
    }

    fn extend(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }

    fn extend_no_newlines(&mut self, bytes: &[u8]) {
        append_short(self, bytes);
    }

    fn extend_prefixed_no_newlines(&mut self, prefix: u8, bytes: &[u8]) {
        append_prefixed(self, prefix, bytes);
    }

    #[inline]
    fn extend_short(&mut self, bytes: &[u8]) {
        append_short(self, bytes);
    }

    #[inline]
    fn extend_prefixed_short(&mut self, prefix: u8, bytes: &[u8]) {
        append_prefixed(self, prefix, bytes);
    }

    #[inline]
    fn write_unquoted_escaped(&mut self, dialect: Dialect, escape: u8, field: &[u8], escape_cr: bool, mysql: bool) {
        append_unquoted_escaped(
            self,
            dialect.delimiter,
            dialect.quote,
            dialect.record_ending.byte(),
            escape_cr,
            escape,
            mysql,
            field,
        );
    }

    #[inline]
    fn write_csv_necessary(&mut self, field: &[u8], is_first: bool) {
        append_csv_field(self, field, is_first);
    }

    #[inline]
    fn write_csv_necessary_prefixed(&mut self, prefix: u8, field: &[u8]) {
        append_csv_field_prefixed(self, prefix, field);
    }

    #[inline]
    fn write_quoted_double(&mut self, quote: u8, field: &[u8]) {
        append_quoted_double(self, quote, field);
    }

    #[inline]
    fn write_quoted_escape(&mut self, quote: u8, escape: u8, field: &[u8]) {
        append_quoted_escape(self, quote, escape, field);
    }

    fn truncate(&mut self, len: usize) {
        self.truncate(len);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NecessaryPath {
    Csv,
    General,
}

#[cfg(any(test, feature = "index"))]
pub(crate) struct CountedSink<'a> {
    pub(crate) buffer: &'a mut Vec<u8>,
    pub(crate) newlines: u64,
}

#[cfg(any(test, feature = "index"))]
impl ByteSink for CountedSink<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.buffer.len()
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.buffer.reserve(additional);
    }

    #[inline]
    fn push(&mut self, byte: u8) {
        self.buffer.push(byte);
        self.newlines += u64::from(byte == b'\n');
    }

    #[inline]
    fn extend(&mut self, bytes: &[u8]) {
        self.newlines += append_counted(self.buffer, bytes);
    }

    #[inline]
    fn extend_no_newlines(&mut self, bytes: &[u8]) {
        append_short(self.buffer, bytes);
    }

    #[inline]
    fn extend_prefixed_no_newlines(&mut self, prefix: u8, bytes: &[u8]) {
        append_prefixed(self.buffer, prefix, bytes);
        self.newlines += u64::from(prefix == b'\n');
    }

    #[inline]
    fn truncate(&mut self, len: usize) {
        self.newlines -= count1(b'\n', &self.buffer[len..]) as u64;
        self.buffer.truncate(len);
    }
}

#[inline]
fn necessary_path(dialect: Dialect) -> NecessaryPath {
    if dialect == Dialect::CSV {
        NecessaryPath::Csv
    } else {
        NecessaryPath::General
    }
}

/// Whether per-field emission can use the plain quoting path or needs
/// NULL-marker and unquoted-escape handling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConfiguredPath {
    /// No NULL markers and no unquoted escaping; [`write_record_field`] suffices.
    Plain,
    /// NULL markers or unquoted escaping are active; dispatch to [`write_configured_field`].
    Configured,
}

/// Classify whether `(dialect, nulls)` can use the plain field-writing path.
#[inline]
const fn configured_path(dialect: Dialect, nulls: Nulls) -> ConfiguredPath {
    if matches!(nulls, Nulls::None) && !dialect.escape.escapes_unquoted() {
        ConfiguredPath::Plain
    } else {
        ConfiguredPath::Configured
    }
}

fn write_non_null_empty<B: ByteSink>(output: &mut B, dialect: Dialect, quoting: Quoting) {
    match quoting {
        Quoting::NonNumeric | Quoting::Always => write_quoted(output, dialect, b""),
        Quoting::Necessary | Quoting::Never | Quoting::Raw => {}
    }
}

/// Write one non-NULL field according to `quoting`.
///
/// This is the per-field body of [`emit_nullable_record_runtime`]'s fast path,
/// lifted out so the push-driven [`DirectEncodeVisitor`] can reach the same
/// writers — including the CSV-specialized [`write_csv_necessary`] — one field
/// at a time. The `quoting` match folds to the selected arm whenever the
/// caller's format is static, so a compile-time format pays nothing for the
/// extra indirection.
#[inline]
pub(crate) fn write_record_field<B: ByteSink>(
    output: &mut B,
    dialect: Dialect,
    quoting: Quoting,
    field: &[u8],
    is_first: bool,
) -> Result<(), Error> {
    match quoting {
        Quoting::Necessary => match necessary_path(dialect) {
            NecessaryPath::Csv => write_csv_necessary(output, field, is_first),
            NecessaryPath::General => write_necessary(output, dialect, field, is_first),
        },
        Quoting::NonNumeric => write_non_numeric(output, dialect, field, is_first),
        Quoting::Always => write_quoted(output, dialect, field),
        Quoting::Never => write_unquoted(output, dialect, field, is_first)?,
        Quoting::Raw => output.extend(field),
    }
    Ok(())
}

/// Precomputed format classification for [`DirectEncodeVisitor`].
///
/// Computed once per emitter so dynamic-format emitters avoid re-evaluating
/// dialect flags on every record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DirectEncodeFlags(u8);

impl DirectEncodeFlags {
    const CSV_NECESSARY: u8 = 1 << 0;
    const INERT_SCALARS: u8 = 1 << 1;
    const UNQUOTED_PLAIN_SCALAR: u8 = 1 << 2;
    const CONFIGURED_PATH: u8 = 1 << 3;

    #[inline]
    const fn new(dialect: Dialect, quoting: Quoting, nulls: Nulls) -> Self {
        let mut bits = 0u8;
        let is_csv_necessary = dialect.delimiter == b','
            && dialect.quote == b'"'
            && matches!(dialect.record_ending, RecordEnding::Newline)
            && matches!(dialect.escape, Escape::DoubleQuote)
            && dialect.comment.is_none()
            && dialect.delimiter_tail().is_empty()
            && dialect.ending_tail().is_empty()
            && matches!(dialect.padding, Padding::Kept)
            && matches!(quoting, Quoting::Necessary)
            && matches!(nulls, Nulls::None);
        if is_csv_necessary {
            bits |= Self::CSV_NECESSARY;
        }
        let inert = scalars_are_inert(dialect);
        if inert {
            bits |= Self::INERT_SCALARS;
            if dialect.delimiter_tail().is_empty()
                && (dialect.escape.escapes_unquoted() || matches!(quoting, Quoting::Necessary | Quoting::Never | Quoting::Raw))
            {
                bits |= Self::UNQUOTED_PLAIN_SCALAR;
            }
        }
        if matches!(configured_path(dialect, nulls), ConfiguredPath::Configured) {
            bits |= Self::CONFIGURED_PATH;
        }
        Self(bits)
    }

    #[inline]
    const fn csv_necessary(self) -> bool {
        (self.0 & Self::CSV_NECESSARY) != 0
    }

    #[inline]
    const fn inert_scalars(self) -> bool {
        (self.0 & Self::INERT_SCALARS) != 0
    }

    #[inline]
    const fn unquoted_plain_scalar(self) -> bool {
        (self.0 & Self::UNQUOTED_PLAIN_SCALAR) != 0
    }

    #[inline]
    const fn path(self) -> ConfiguredPath {
        if (self.0 & Self::CONFIGURED_PATH) != 0 {
            ConfiguredPath::Configured
        } else {
            ConfiguredPath::Plain
        }
    }
}

/// Prepared format parameters and precomputed fast-path flags for
/// [`DirectEncodeVisitor`].
///
/// Keeping the fields private guarantees the cached flags always match
/// `dialect`, `quoting`, and `nulls`, while still computing the classification
/// once per emitter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectEncodeFormat {
    dialect: Dialect,
    quoting: Quoting,
    nulls: Nulls,
    flags: DirectEncodeFlags,
}

impl DirectEncodeFormat {
    /// Prepare direct-encoding options and derive their fast-path flags once.
    #[inline]
    pub(crate) const fn new(dialect: Dialect, quoting: Quoting, nulls: Nulls) -> Self {
        Self {
            dialect,
            quoting,
            nulls,
            flags: DirectEncodeFlags::new(dialect, quoting, nulls),
        }
    }

    #[inline]
    pub(crate) const fn dialect(self) -> Dialect {
        self.dialect
    }

    #[inline]
    pub(crate) const fn quoting(self) -> Quoting {
        self.quoting
    }

    #[inline]
    pub(crate) const fn nulls(self) -> Nulls {
        self.nulls
    }

    #[inline]
    pub(crate) const fn csv_necessary(self) -> bool {
        self.flags.csv_necessary()
    }

    #[inline]
    fn for_format<F: CsvFormat>(self) -> Self {
        let written = const {
            match F::OPTIONS {
                Some(options) => Some(Self::new(write_dialect(options), options.quoting, options.nulls)),
                None => None,
            }
        };
        written.unwrap_or(self)
    }
}

/// Push-driven emitter that frames configured fields straight into
/// rollback-capable output, one field at a time.
///
/// This is the shared core behind native
/// [`CsvEncode`](crate::encoding::CsvEncode) and Serde record emission: rather
/// than staging every field in a [`ByteRecord`](crate::ByteRecord) and copying
/// the record out, both drive this visitor field by field. Quoting, escaping
/// and NULL handling are applied as each field arrives, so nothing is copied
/// twice. If a later field, formatter, field-count check or Serde operation
/// fails, the caller truncates the output back to the record start, leaving no
/// partial record behind.
///
/// The visitor writes the record's fields; [`finish`] then appends the
/// terminator and reports the field count.
///
/// [`finish`]: DirectEncodeVisitor::finish
pub(crate) struct DirectEncodeVisitor<'output, F: CsvFormat, B: ByteSink> {
    output: &'output mut B,
    format: DirectEncodeFormat,
    record_start: usize,
    field_count: usize,
    only_field_was_non_null_empty: bool,
    marker: PhantomData<fn() -> F>,
}

impl<'output, F: CsvFormat, B: ByteSink> DirectEncodeVisitor<'output, F, B> {
    #[inline]
    pub(crate) fn new(output: &'output mut B, format: DirectEncodeFormat) -> Self {
        let record_start = output.len();
        Self::resume(output, format, record_start, 0, false)
    }

    #[inline]
    pub(crate) fn resume(
        output: &'output mut B,
        format: DirectEncodeFormat,
        record_start: usize,
        field_count: usize,
        only_field_was_non_null_empty: bool,
    ) -> Self {
        Self {
            output,
            format: format.for_format::<F>(),
            record_start,
            field_count,
            only_field_was_non_null_empty,
            marker: PhantomData,
        }
    }

    #[inline]
    pub(crate) const fn state(&self) -> (usize, bool) {
        (self.field_count, self.only_field_was_non_null_empty)
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "folds static format flags to compile-time constants")]
    fn resolved_format(&self) -> DirectEncodeFormat {
        self.format.for_format::<F>()
    }

    /// Frame one non-NULL field.
    ///
    /// Chooses the same writer [`emit_nullable_record_runtime`] and
    /// [`emit_nullable_record`] use for the configured NULL policy.
    #[inline]
    pub(crate) fn write_field(&mut self, field: &[u8]) -> Result<(), Error> {
        let format = self.resolved_format();
        // #[gamma::skip(cond.always_false, reason = "the generic path below emits the same CSV bytes and updates the same field state")]
        if format.flags.csv_necessary() {
            let field_count = self.field_count;
            self.field_count = field_count + 1;
            if field_count != 0 {
                write_csv_necessary_prefixed(self.output, b',', field);
            } else {
                self.only_field_was_non_null_empty = field.is_empty();
                write_csv_necessary(self.output, field, true);
            }
            return Ok(());
        }
        let dialect = format.dialect;
        let quoting = format.quoting;
        let nulls = format.nulls;
        if self.field_count != 0 {
            write_delimiter(self.output, dialect);
        }
        self.field_count += 1;
        let is_first = self.field_count == 1;
        // #[gamma::skip(cond.always_true, reason = "only_field_was_non_null_empty is read only when the final field_count is one")]
        if is_first {
            self.only_field_was_non_null_empty = field.is_empty();
        }
        match format.flags.path() {
            // #[gamma::skip(match_guard.always_false, reason = "the next Plain arm dispatches Necessary to the same write_necessary implementation")]
            ConfiguredPath::Plain if quoting == Quoting::Necessary => {
                write_necessary(self.output, dialect, field, is_first);
                Ok(())
            }
            ConfiguredPath::Plain => {
                write_record_field(self.output, dialect, quoting, field, is_first).map_err(|err| err.with_field_index(self.field_count - 1))
            }
            ConfiguredPath::Configured => write_configured_field(self.output, dialect, quoting, nulls, field, is_first)
                .map_err(|err| err.with_field_index(self.field_count - 1)),
        }
    }

    /// Frame a rendered numeric or boolean scalar field.
    ///
    /// Produces the same bytes as [`Self::write_field`]. When
    /// [`scalars_are_inert`] holds for the dialect, no byte of the field can
    /// need quoting or escaping and the field can match no NULL marker, so the
    /// byte scan is skipped and only the quoting policy decides whether to
    /// quote it.
    #[inline]
    pub(crate) fn write_scalar_field(&mut self, scalar: RenderedScalar<'_>) -> Result<(), Error> {
        let format = self.resolved_format();
        // #[gamma::skip(cond.always_false, reason = "the scalar or ordinary field path below emits the same inert unquoted scalar")]
        if format.flags.unquoted_plain_scalar() {
            let dialect = format.dialect;
            let field_count = self.field_count;
            self.field_count = field_count + 1;
            if field_count != 0 {
                self.output.extend_prefixed_no_newlines(dialect.delimiter, scalar.as_bytes());
            } else {
                self.output.extend_no_newlines(scalar.as_bytes());
            }
            return Ok(());
        }
        // #[gamma::skip(cond.always_true, reason = "write_field is the byte-equivalent general implementation for rendered scalars")]
        if !format.flags.inert_scalars() {
            return self.write_field(scalar.as_bytes());
        }
        let dialect = format.dialect;
        let field_count = self.field_count;
        self.field_count = field_count + 1;
        let quoted = !dialect.escape.escapes_unquoted()
            && match format.quoting {
                Quoting::Always => true,
                Quoting::NonNumeric => !scalar.is_number(),
                Quoting::Necessary | Quoting::Never | Quoting::Raw => false,
            };
        if quoted {
            if field_count != 0 {
                write_delimiter(self.output, dialect);
            }
            self.output.push(dialect.quote);
            self.output.extend_no_newlines(scalar.as_bytes());
            self.output.push(dialect.quote);
        } else if
        // #[gamma::skip(cond.always_false, reason = "the final branch writes the same delimiter and scalar separately")]
        field_count != 0 && dialect.delimiter_tail().is_empty() {
            self.output.extend_prefixed_no_newlines(dialect.delimiter, scalar.as_bytes());
        } else {
            if field_count != 0 {
                write_delimiter(self.output, dialect);
            }
            self.output.extend_no_newlines(scalar.as_bytes());
        }
        Ok(())
    }

    /// Frame one explicit NULL field, exactly as [`emit_nullable_record`] would.
    #[inline]
    pub(crate) fn write_null_field(&mut self) {
        let format = self.resolved_format();
        let dialect = format.dialect;
        let quoting = format.quoting;
        let nulls = format.nulls;
        if self.field_count != 0 {
            write_delimiter(self.output, dialect);
        }
        self.field_count += 1;
        if nulls == Nulls::None {
            // Under `Nulls::None` an absent value is an empty field, which is
            // writable under every policy.
            self.only_field_was_non_null_empty = true;
            write_non_null_empty(self.output, dialect, quoting);
        } else {
            write_null(self.output, nulls);
        }
    }

    /// Quote a lone empty field when required by [`Quoting::Necessary`].
    ///
    /// Splices in `""` to match [`emit_nullable_record_runtime`] and
    /// [`emit_nullable_record`].
    #[inline]
    fn apply_single_empty_fixup(&mut self) {
        let format = self.resolved_format();
        if self.only_field_was_non_null_empty && format.quoting == Quoting::Necessary && self.output.len() == self.record_start {
            self.output.extend(&[format.dialect.quote, format.dialect.quote]);
        }
    }

    /// Finish the record, writing its terminator, and return the field count.
    #[inline]
    pub(crate) fn finish(mut self) -> usize {
        self.apply_single_empty_fixup();
        finish_record(self.output, self.resolved_format().dialect);
        self.field_count
    }
}

impl<F: CsvFormat, B: ByteSink> EncodeVisitor for DirectEncodeVisitor<'_, F, B> {
    #[inline]
    fn visit_field(&mut self, index: usize, name: &'static str, bytes: &[u8]) -> Result<(), Error> {
        self.write_field(bytes)
            .map_err(|err| err.with_field_index(index).with_field_name(name))
    }

    #[inline]
    fn visit_null(&mut self, _index: usize, _name: &'static str) -> Result<(), Error> {
        self.write_null_field();
        Ok(())
    }

    #[inline]
    fn visit_scalar(&mut self, index: usize, name: &'static str, scalar: RenderedScalar<'_>) -> Result<(), Error> {
        self.write_scalar_field(scalar)
            .map_err(|err| err.with_field_index(index).with_field_name(name))
    }
}

/// Report whether no byte of a [`RenderedScalar`] can act as structure under
/// `dialect`.
///
/// Such text holds only ASCII letters, ASCII digits, `-` and `.`; `+` is ruled
/// out as well, as the other sign [`is_numeric`] accepts. When none of those is
/// the delimiter, the quote, the record ending's byte, an escape byte or the
/// comment byte, the field never needs quoting for its bytes and holds nothing
/// to escape. It is also never empty and never `\N`, so no NULL marker can
/// match it either.
#[inline]
const fn scalars_are_inert(dialect: Dialect) -> bool {
    const fn scalar_byte(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')
    }
    let escape = match dialect.escape {
        Escape::DoubleQuote => dialect.quote,
        Escape::Backslash(escape) | Escape::Unquoted(escape) => escape,
        Escape::Mysql => b'\\',
    };
    let comment = match dialect.comment {
        Some(comment) => comment,
        None => dialect.quote,
    };
    !scalar_byte(dialect.delimiter)
        && !scalar_byte(dialect.quote)
        && !scalar_byte(dialect.record_ending.byte())
        && !scalar_byte(escape)
        && !scalar_byte(comment)
}

// Static formats fold `F::OPTIONS` to immediates; `Dynamic` keeps the value the
// emitter passed in. These must stay `#[inline(always)]` so the fold happens in
// the calling kernel.

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
)]
pub(crate) fn fmt_dialect<F: CsvFormat>(dialect: Dialect) -> Dialect {
    let written = const {
        match F::OPTIONS {
            Some(options) => Some(write_dialect(options)),
            None => None,
        }
    };
    written.unwrap_or(dialect)
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
)]
pub(crate) fn fmt_quoting<F: CsvFormat>(quoting: Quoting) -> Quoting {
    F::OPTIONS.map_or(quoting, |options| options.quoting)
}

#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
)]
pub(crate) fn fmt_nulls<F: CsvFormat>(nulls: Nulls) -> Nulls {
    F::OPTIONS.map_or(nulls, |options| options.nulls)
}

#[inline]
pub(crate) fn emit_record<F, B, I, T>(output: &mut B, dialect: Dialect, quoting: Quoting, fields: I) -> Result<usize, Error>
where
    F: CsvFormat,
    B: ByteSink,
    I: IntoIterator<Item = T>,
    T: AsRef<[u8]>,
{
    emit_record_runtime(output, fmt_dialect::<F>(dialect), fmt_quoting::<F>(quoting), fields)
}

pub(crate) fn emit_record_runtime<B, I, T>(output: &mut B, dialect: Dialect, quoting: Quoting, fields: I) -> Result<usize, Error>
where
    B: ByteSink,
    I: IntoIterator<Item = T>,
    T: AsRef<[u8]>,
{
    let record_start = output.len();
    let mut fields = fields.into_iter();
    let Some(first) = fields.next() else {
        finish_record(output, dialect);
        return Ok(0);
    };
    match quoting {
        Quoting::Necessary => {
            let mut field_count = 1;
            match necessary_path(dialect) {
                NecessaryPath::Csv => {
                    if record_start == 0 {
                        let (lower, _) = fields.size_hint();
                        if lower > 0 {
                            // Heuristic initial reservation: assume ~16 bytes per remaining field,
                            // bounded between 64 bytes and MAX_SPECULATIVE_RECORD_RESERVE_BYTES.
                            output.reserve(lower.saturating_mul(16).clamp(64, MAX_SPECULATIVE_RECORD_RESERVE_BYTES));
                        }
                    }
                    write_csv_necessary(output, first.as_ref(), true);
                    for field in fields {
                        field_count += 1;
                        write_csv_necessary_prefixed(output, b',', field.as_ref());
                    }
                }
                NecessaryPath::General => {
                    write_necessary(output, dialect, first.as_ref(), true);
                    for field in fields {
                        field_count += 1;
                        write_delimiter(output, dialect);
                        write_necessary(output, dialect, field.as_ref(), false);
                    }
                }
            }
            if output.len() == record_start {
                output.extend(&[dialect.quote, dialect.quote]);
            }
            finish_record(output, dialect);
            Ok(field_count)
        }
        Quoting::NonNumeric => {
            let mut field_count = 1;
            write_non_numeric(output, dialect, first.as_ref(), true);
            for field in fields {
                field_count += 1;
                write_delimiter(output, dialect);
                write_non_numeric(output, dialect, field.as_ref(), false);
            }
            finish_record(output, dialect);
            Ok(field_count)
        }
        Quoting::Always => {
            let mut field_count = 1;
            write_quoted(output, dialect, first.as_ref());
            for field in fields {
                field_count += 1;
                write_delimiter(output, dialect);
                write_quoted(output, dialect, field.as_ref());
            }
            finish_record(output, dialect);
            Ok(field_count)
        }
        Quoting::Never => (|| {
            let mut field_count = 1;
            let result: Result<(), Error> = (|| {
                write_unquoted(output, dialect, first.as_ref(), true)?;
                for field in fields {
                    field_count += 1;
                    write_delimiter(output, dialect);
                    write_unquoted(output, dialect, field.as_ref(), false)?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                output.truncate(record_start);
                return Err(error.with_field_index(field_count - 1));
            }
            finish_record(output, dialect);
            Ok(field_count)
        })(),
        Quoting::Raw => {
            let mut field_count = 1;
            output.extend_short(first.as_ref());
            // #[gamma::skip(cond.always_false, reason = "write_delimiter emits exactly the one-byte prefix when the tail is empty")]
            if dialect.delimiter_tail().is_empty() {
                for field in fields {
                    field_count += 1;
                    output.extend_prefixed_short(dialect.delimiter, field.as_ref());
                }
            } else {
                for field in fields {
                    field_count += 1;
                    write_delimiter(output, dialect);
                    output.extend_short(field.as_ref());
                }
            }
            finish_record(output, dialect);
            Ok(field_count)
        }
    }
}

#[inline]
pub(crate) fn emit_nullable_record<F, B, I, T>(
    output: &mut B,
    dialect: Dialect,
    quoting: Quoting,
    nulls: Nulls,
    fields: I,
) -> Result<usize, Error>
where
    F: CsvFormat,
    B: ByteSink,
    I: IntoIterator<Item = Option<T>>,
    T: AsRef<[u8]>,
{
    emit_nullable_record_runtime(
        output,
        fmt_dialect::<F>(dialect),
        fmt_quoting::<F>(quoting),
        fmt_nulls::<F>(nulls),
        fields,
    )
}

pub(crate) fn emit_nullable_record_runtime<B, I, T>(
    output: &mut B,
    dialect: Dialect,
    quoting: Quoting,
    nulls: Nulls,
    fields: I,
) -> Result<usize, Error>
where
    B: ByteSink,
    I: IntoIterator<Item = Option<T>>,
    T: AsRef<[u8]>,
{
    let record_start = output.len();
    let mut field_count = 0;
    let mut only_field_was_non_null_empty = false;
    for field in fields {
        if field_count != 0 {
            write_delimiter(output, dialect);
        }
        field_count += 1;
        match field {
            None if nulls == Nulls::None => {
                only_field_was_non_null_empty = true;
                // Every reason to reject a field is a property of its bytes, so
                // an empty one is writable under every policy and this cannot
                // fail. The rollback the other arms need is therefore absent.
                write_non_null_empty(output, dialect, quoting);
            }
            None => write_null(output, nulls),
            Some(field) => {
                let field = field.as_ref();
                only_field_was_non_null_empty = field.is_empty();
                if let Err(error) = write_configured_field(output, dialect, quoting, nulls, field, field_count == 1) {
                    output.truncate(record_start);
                    return Err(error.with_field_index(field_count - 1));
                }
            }
        }
    }
    if only_field_was_non_null_empty && output.len() == record_start && quoting == Quoting::Necessary {
        output.extend(&[dialect.quote, dialect.quote]);
    }
    finish_record(output, dialect);
    Ok(field_count)
}

pub(crate) fn write_configured_field<B: ByteSink>(
    output: &mut B,
    dialect: Dialect,
    quoting: Quoting,
    nulls: Nulls,
    field: &[u8],
    is_first: bool,
) -> Result<(), Error> {
    if let Some(escape) = dialect.escape.unquoted_byte() {
        if nulls == Nulls::Mysql && field == b"\\N" {
            output.extend(&[escape, b'\\', b'N']);
            return Ok(());
        }
        if loses_padding(dialect.padding, field, is_first) {
            return Err(Error::detailed(
                ErrorKind::Encode,
                "field has edge whitespace the format strips, and unquoted escaping cannot keep it",
            ));
        }
        write_unquoted_escaped_field(output, dialect, escape, field, is_first);
        return Ok(());
    }
    if nulls == Nulls::PostgresCsv && field.is_empty() {
        write_quoted(output, dialect, field);
        return Ok(());
    }
    if nulls == Nulls::Mysql && field == b"\\N" {
        match quoting {
            Quoting::Necessary | Quoting::NonNumeric | Quoting::Always => {
                write_quoted(output, dialect, field);
                return Ok(());
            }
            Quoting::Never | Quoting::Raw => {
                return Err(Error::detailed(
                    ErrorKind::Encode,
                    "a non-NULL MySQL \\N field requires quoting or unquoted escaping",
                ));
            }
        }
    }
    match quoting {
        Quoting::Necessary => write_necessary(output, dialect, field, is_first),
        Quoting::NonNumeric => write_non_numeric(output, dialect, field, is_first),
        Quoting::Always => write_quoted(output, dialect, field),
        Quoting::Never => write_unquoted(output, dialect, field, is_first)?,
        Quoting::Raw => output.extend(field),
    }
    Ok(())
}

pub(crate) fn write_null<B: ByteSink>(output: &mut B, nulls: Nulls) {
    if nulls == Nulls::Mysql {
        output.extend(b"\\N");
    }
}

/// Write a field for a dialect that escapes rather than quotes.
///
/// `MySQL` and Python's `QUOTE_NONE`-plus-`escapechar` share the shape --
/// nothing is ever quoted, so every byte that would otherwise read as
/// structure is prefixed with `escape` instead. They differ in one place: the
/// control bytes `MySQL` spells with a letter, which Python writes literally
/// after the escape.
pub(crate) fn write_unquoted_escaped_field<B: ByteSink>(output: &mut B, dialect: Dialect, escape: u8, field: &[u8], is_first: bool) {
    let mysql = dialect.escape == Escape::Mysql;
    // Under both line endings a reader takes a `\r` as part of the ending, so
    // a literal one must be escaped like the ending byte itself.
    let escape_cr = matches!(dialect.record_ending, RecordEnding::Newline | RecordEnding::CrLf);
    // A leading BOM or comment byte would be read as structure, and this
    // syntax cannot quote a field, so escape that byte instead. The quote byte
    // is escaped for the same reason: a parser with quoting enabled would read
    // a bare leading quote as opening one.
    let start = if is_first && (field.starts_with(b"\xEF\xBB\xBF") || field.first().is_some_and(|&byte| dialect.comment == Some(byte))) {
        output.extend_short(&[escape, field[0]]);
        1
    } else {
        0
    };
    output.write_unquoted_escaped(dialect, escape, &field[start..], escape_cr, mysql);
}

#[cfg(any(test, feature = "benchmarking"))]
pub(crate) fn benchmark_unquoted_escape(output: &mut Vec<u8>, field: &[u8]) {
    write_unquoted_escaped_field(output, Dialect::PYTHON_ESCAPED, b'\\', field, false);
}

pub(crate) fn validate_field_count(policy: FieldCount, expected: &mut Option<usize>, actual: usize) -> Result<(), Error> {
    let required = match policy {
        FieldCount::Flexible => return Ok(()),
        FieldCount::Exact(required) => required,
        FieldCount::MatchFirst => {
            if let Some(required) = *expected {
                required
            } else {
                *expected = Some(actual);
                return Ok(());
            }
        }
    };
    if actual == required {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::FieldCountMismatch {
                expected: required,
                actual,
            },
            Location::UNKNOWN,
        ))
    }
}

/// Write the delimiter between two fields.
///
/// A single-byte dialect writes one byte, as it always did; the test that says
/// so is constant for every built-in.
#[inline(always)]
#[expect(
    clippy::inline_always,
    reason = "the tail test has to fold to a constant at each of the six call sites, which only happens once this body is inlined into them"
)]
fn write_delimiter<B: ByteSink>(output: &mut B, dialect: Dialect) {
    output.push(dialect.delimiter);
    if
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "an empty delimiter tail extends every supported sink by zero bytes, without allocation, state changes, or errors")]
    !dialect.delimiter_tail().is_empty() {
        output.extend(dialect.delimiter_tail().as_slice());
    }
}

pub(crate) fn finish_record<B: ByteSink>(output: &mut B, dialect: Dialect) {
    if dialect.record_ending == RecordEnding::CrLf {
        output.push(b'\r');
    }
    output.push(dialect.record_ending.byte());
    if !dialect.ending_tail().is_empty() {
        output.extend(dialect.ending_tail().as_slice());
    }
}

fn write_necessary<B: ByteSink>(output: &mut B, dialect: Dialect, field: &[u8], is_first: bool) {
    if needs_quotes(dialect, field, is_first) {
        write_quoted(output, dialect, field);
    } else {
        output.extend(field);
    }
}

#[inline]
pub(crate) fn write_csv_necessary<B: ByteSink>(output: &mut B, field: &[u8], is_first: bool) {
    output.write_csv_necessary(field, is_first);
}

#[inline]
pub(crate) fn write_csv_necessary_prefixed<B: ByteSink>(output: &mut B, prefix: u8, field: &[u8]) {
    output.write_csv_necessary_prefixed(prefix, field);
}

#[inline]
pub(crate) fn write_csv_record_slices(output: &mut Vec<u8>, fields: &[&[u8]]) -> Result<(), Error> {
    if fields.len() == 1 && fields[0].is_empty() {
        output.extend_from_slice(b"\"\"\n");
        return Ok(());
    }
    append_csv_record(output, fields).map_err(|_err| Error::detailed(ErrorKind::Encode, "CSV record exceeds output buffer capacity"))
}

/// Report whether the default format must quote `field`.
///
/// Quotes are required when the first field starts with a UTF-8 BOM
/// (`0xEF 0xBB 0xBF`) or when any byte in `field` is `,`, `"`, `\n`, or `\r`.
/// Delegates to [`needs_csv_quotes_fast`], which scans with `contains_any4`.
#[inline]
pub(crate) fn needs_csv_quotes(field: &[u8], is_first: bool) -> bool {
    needs_csv_quotes_fast(field, is_first)
}

fn write_non_numeric<B: ByteSink>(output: &mut B, dialect: Dialect, field: &[u8], is_first: bool) {
    if needs_quotes(dialect, field, is_first) || !is_numeric(field) {
        write_quoted(output, dialect, field);
    } else {
        output.extend(field);
    }
}

fn is_numeric(field: &[u8]) -> bool {
    match scan_numeric(field) {
        NumericScan::Numeric => true,
        NumericScan::NotNumeric => false,
        NumericScan::Fallback => str::from_utf8(field).is_ok_and(|field| field.parse::<f64>().is_ok()),
    }
}

/// The outcome of a byte-level scan for the common integer/decimal grammar.
enum NumericScan {
    /// Only ASCII sign, digits and at most one `.`, with at least one digit:
    /// always accepted by `f64::from_str`, so the caller can skip the parse.
    Numeric,
    /// Contains a byte that can never appear in any `f64::from_str`-accepted
    /// text (any non-ASCII byte, whitespace, most punctuation, and so on):
    /// always rejected by `f64::from_str`, so the caller can skip the parse.
    NotNumeric,
    /// Contains only bytes that could belong to a valid float, but not in the
    /// plain digit/dot shape above — an exponent, `inf`/`infinity`/`nan` in
    /// either case, a second `.`, or a malformed mix of those. Full grammar
    /// recognition is more work than the fallback parse it exists to
    /// replace, so the caller runs that parse instead of duplicating it.
    Fallback,
}

/// Classify `field` as plain decimal, non-numeric, or needing full float parsing.
///
/// Scans for an optional leading `+` or `-` followed by ASCII digits and at
/// most one `.`, with at least one digit anywhere (including leading-dot and
/// trailing-dot forms such as `.5` and `1.`), without validating UTF-8 or
/// invoking `f64::from_str`. Bytes that can appear in exponents or
/// `inf`/`infinity`/`nan` (case-insensitive) return [`NumericScan::Fallback`]
/// so the caller defers to the exact parser.
fn scan_numeric(field: &[u8]) -> NumericScan {
    let body = match field {
        [b'+' | b'-', rest @ ..] => rest,
        _ => field,
    };
    let mut seen_digit = false;
    let mut seen_dot = false;
    for &byte in body {
        match byte {
            b'0'..=b'9' => seen_digit = true,
            b'.' if !seen_dot => seen_dot = true,
            b'.' | b'e' | b'E' | b'i' | b'I' | b'n' | b'N' | b'f' | b'F' | b'a' | b'A' | b'y' | b'Y' => return NumericScan::Fallback,
            _ => return NumericScan::NotNumeric,
        }
    }
    if seen_digit {
        NumericScan::Numeric
    } else {
        // Only a `.`, e.g. "." or "-.": never accepted by `f64::from_str`.
        NumericScan::NotNumeric
    }
}

fn write_unquoted<B: ByteSink>(output: &mut B, dialect: Dialect, field: &[u8], is_first: bool) -> Result<(), Error> {
    if needs_quotes(dialect, field, is_first) {
        return Err(Error::detailed(ErrorKind::Encode, "field requires quoting"));
    }
    output.extend(field);
    Ok(())
}

#[cold]
#[inline(never)]
fn unreachable_unquoted_escape() -> ! {
    unreachable!("unquoted-escape dialects are written by write_unquoted_escaped_field")
}

#[inline]
pub(crate) fn write_quoted<B: ByteSink>(output: &mut B, dialect: Dialect, field: &[u8]) {
    match dialect.escape {
        Escape::DoubleQuote => output.write_quoted_double(dialect.quote, field),
        Escape::Backslash(escape) => output.write_quoted_escape(dialect.quote, escape, field),
        Escape::Mysql | Escape::Unquoted(_) => unreachable_unquoted_escape(),
    }
}

#[inline]
pub(crate) fn needs_quotes(dialect: Dialect, field: &[u8], is_first: bool) -> bool {
    if is_first && (field.starts_with(b"\xEF\xBB\xBF") || dialect.comment.is_some_and(|comment| field.first() == Some(&comment))) {
        return true;
    }
    if loses_padding(dialect.padding, field, is_first) {
        return true;
    }
    let delimiter = dialect.delimiter;
    let quote = dialect.quote;
    let record_ending = dialect.record_ending.byte();
    let newline = matches!(dialect.record_ending, RecordEnding::Newline | RecordEnding::CrLf);

    if newline {
        contains_any4(delimiter, quote, record_ending, b'\r', field)
    } else {
        contains_any3(delimiter, quote, record_ending, field)
    }
}

/// Scan a field for bytes that force quoting, using SIMD / membership scans.
#[cfg(any(test, feature = "benchmarking"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of per-field quoting loops")]
fn needs_quotes_blocks(delimiter: u8, quote: u8, record_ending: u8, newline: bool, field: &[u8]) -> bool {
    if newline {
        contains_any4(delimiter, quote, record_ending, b'\r', field)
    } else {
        contains_any3(delimiter, quote, record_ending, field)
    }
}

/// Scan a field for bytes that force quoting.
#[cfg(any(test, feature = "benchmarking"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "inlining hoists SIMD splats out of per-field quoting loops")]
fn needs_quotes_words(delimiter: u8, quote: u8, record_ending: u8, newline: bool, field: &[u8]) -> bool {
    if newline {
        contains_any4(delimiter, quote, record_ending, b'\r', field)
    } else {
        contains_any3(delimiter, quote, record_ending, field)
    }
}

#[cfg(any(test, feature = "benchmarking"))]
const fn benchmark_dialect(record_ending: RecordEnding) -> Dialect {
    Dialect {
        record_ending,
        ..Dialect::CSV
    }
}

#[cfg(any(test, feature = "benchmarking"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hoists SIMD splats out of benchmark loops")]
pub(crate) fn benchmark_needs_quotes(record_ending: RecordEnding, field: &[u8]) -> bool {
    needs_quotes(benchmark_dialect(record_ending), field, false)
}

#[cfg(any(test, feature = "benchmarking"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hoists SIMD splats out of benchmark loops")]
pub(crate) fn benchmark_needs_csv_quotes(field: &[u8]) -> bool {
    needs_csv_quotes(field, false)
}

#[cfg(any(test, feature = "benchmarking"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hoists SIMD splats out of benchmark loops")]
pub(crate) fn benchmark_needs_quotes_blocks(record_ending: RecordEnding, field: &[u8]) -> bool {
    let dialect = benchmark_dialect(record_ending);
    needs_quotes_blocks(
        dialect.delimiter,
        dialect.quote,
        dialect.record_ending.byte(),
        matches!(record_ending, RecordEnding::Newline | RecordEnding::CrLf),
        field,
    )
}

#[cfg(any(test, feature = "benchmarking"))]
#[inline(always)]
#[expect(clippy::inline_always, reason = "hoists SIMD splats out of benchmark loops")]
pub(crate) fn benchmark_needs_quotes_words(record_ending: RecordEnding, field: &[u8]) -> bool {
    let dialect = benchmark_dialect(record_ending);
    needs_quotes_words(
        dialect.delimiter,
        dialect.quote,
        dialect.record_ending.byte(),
        matches!(record_ending, RecordEnding::Newline | RecordEnding::CrLf),
        field,
    )
}

#[cfg(any(test, feature = "benchmarking"))]
const fn benchmark_quoted_capacity(field: &[u8]) -> usize {
    field.len().saturating_mul(2).saturating_add(2)
}

#[cfg(any(test, feature = "benchmarking"))]
pub(crate) fn benchmark_escape_double_quote(field: &[u8], repetitions: usize) -> usize {
    let dialect = Dialect::default();
    let mut output = Vec::with_capacity(benchmark_quoted_capacity(field));
    #[cfg(test)]
    let capacity = output.capacity();
    let mut bytes = 0;
    for _ in 0..repetitions {
        output.clear();
        write_quoted(&mut output, dialect, field);
        #[cfg(test)]
        assert_eq!(
            output.capacity(),
            capacity,
            "the quoting benchmark must reuse its preallocated buffer"
        );
        bytes += output.len();
    }
    bytes
}

#[cfg(test)]
mod mutation_tests;

#[cfg(test)]
mod tests {
    use core::str;

    use super::{
        ByteSink, ConfiguredPath, DirectEncodeVisitor, NecessaryPath, NumericScan, SIMD_QUOTING_SCAN_BYTES, configured_path,
        emit_nullable_record_runtime, emit_record_runtime, is_numeric, necessary_path, needs_csv_quotes, needs_quotes, needs_quotes_blocks,
        needs_quotes_words, scan_numeric, validate_field_count, write_configured_field, write_null, write_record_field, write_unquoted,
        write_unquoted_escaped_field,
    };
    #[cfg(any(test, feature = "index"))]
    use super::{CountedSink, Padding};
    #[cfg(any(test, feature = "multibyte"))]
    use crate::config::Tail;
    use crate::config::{
        Dialect, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Nulls, ParseOptions, Quoting, RecordEnding, Whitespace,
    };
    use crate::encoding::{EncodeField, EncodeVisitor};
    use crate::format::{Csv, CsvFormat, Dynamic};
    use crate::stream::adapters::SliceReader;
    use crate::{Error, ErrorKind, Location};

    #[cfg(any(test, feature = "index"))]
    #[test]
    fn counted_sink_rollback_restores_embedded_line_counts_and_previous_records() {
        let dialect = Dialect {
            escape: Escape::Unquoted(b'\\'),
            padding: Padding::Trimmed,
            ..Dialect::CSV
        };
        let mut buffer = b"previous\n".to_vec();
        let mut output = CountedSink {
            buffer: &mut buffer,
            newlines: 1,
        };
        let error = emit_nullable_record_runtime(
            &mut output,
            dialect,
            Quoting::Never,
            Nulls::None,
            [Some(b"one\ntwo".as_slice()), Some(b" leading")],
        )
        .expect_err("unquoted escaping cannot preserve trimmed edge spaces");
        assert_eq!(error.kind(), crate::ErrorKind::Encode);
        assert_eq!(output.buffer.as_slice(), b"previous\n");
        assert_eq!(output.newlines, 1);
        emit_nullable_record_runtime(
            &mut output,
            dialect,
            Quoting::Never,
            Nulls::None,
            [Some(b"one\ntwo".as_slice()), Some(b"kept")],
        )
        .expect("a failed record must not poison the sink");
        assert_eq!(output.buffer.as_slice(), b"previous\none\\\ntwo,kept\n");
        assert_eq!(output.newlines, 3);
    }

    #[test]
    fn necessary_field_writing_respects_non_csv_delimiters() {
        let mut output = b"prefix;".to_vec();
        write_record_field(&mut output, Dialect::SEMICOLON, Quoting::Necessary, b"one;two", false).expect("quote a semicolon field");
        assert_eq!(output, b"prefix;\"one;two\"");
    }

    #[test]
    #[should_panic(expected = "unquoted-escape dialects are written by write_unquoted_escaped_field")]
    fn quoted_writing_rejects_mysql_escaping() {
        super::write_quoted(&mut Vec::new(), FormatOptions::MYSQL.dialect, b"value");
    }

    #[test]
    #[should_panic(expected = "unquoted-escape dialects are written by write_unquoted_escaped_field")]
    fn quoted_writing_rejects_unquoted_escaping() {
        let dialect = Dialect {
            escape: Escape::Unquoted(b'\\'),
            ..Dialect::CSV
        };
        super::write_quoted(&mut Vec::new(), dialect, b"value");
    }

    #[test]
    fn unquoted_escape_runs_match_scalar_across_word_boundaries() {
        let dialect = Dialect::PYTHON_ESCAPED;
        for width in 127..=137 {
            let mut field = vec![b'x'; width];
            for &offset in &[7, 8, 63, 64, width - 1] {
                for &byte in b"\"\\,\r\n" {
                    field[offset] = byte;
                    let mut scalar = TracingSink::default();
                    let mut actual = Vec::new();
                    write_unquoted_escaped_field(&mut scalar, dialect, b'\\', &field, false);
                    write_unquoted_escaped_field(&mut actual, dialect, b'\\', &field, false);
                    assert_eq!(actual, scalar.bytes);
                    field[offset] = b'x';
                }
            }
        }
        let fields = [
            b"\0\x08\n\r\t\x1A\\,\"".to_vec(),
            [b"\xEF\xBB\xBF".as_slice(), &[b'x'; 136]].concat(),
            [b"#".as_slice(), &[b'x'; 136]].concat(),
            vec![b','; 136],
        ];
        let mut commented = Dialect::PYTHON_ESCAPED;
        commented.comment = Some(b'#');
        for dialect in [Dialect::PYTHON_ESCAPED, Dialect::MYSQL, commented] {
            for field in &fields {
                for is_first in [false, true] {
                    let mut scalar = TracingSink::default();
                    let mut actual = Vec::new();
                    write_unquoted_escaped_field(&mut scalar, dialect, b'\\', field, is_first);
                    write_unquoted_escaped_field(&mut actual, dialect, b'\\', field, is_first);
                    assert_eq!(actual, scalar.bytes);
                }
            }
        }
    }

    #[test]
    fn nullable_record_shapes_and_literal_null_failures_preserve_committed_bytes() {
        type Case<'a> = (&'a [Option<&'a [u8]>], Nulls, Quoting, Option<&'a [u8]>);
        let cases: &[Case<'_>] = &[
            (&[], Nulls::None, Quoting::Necessary, Some(b"\n")),
            (&[None], Nulls::None, Quoting::Necessary, Some(b"\"\"\n")),
            (&[None], Nulls::PostgresCsv, Quoting::Necessary, Some(b"\n")),
            (&[Some(b"")], Nulls::None, Quoting::Necessary, Some(b"\"\"\n")),
            (&[Some(b"")], Nulls::None, Quoting::Raw, Some(b"\n")),
            (&[Some(b"a"), None, Some(b"b")], Nulls::None, Quoting::Necessary, Some(b"a,,b\n")),
            (&[Some(b"ok"), Some(b"bad,field")], Nulls::None, Quoting::Never, None),
            (&[Some(b"\\N")], Nulls::Mysql, Quoting::Never, None),
            (&[Some(b"\\N")], Nulls::Mysql, Quoting::Raw, None),
            (&[Some(b"\\N")], Nulls::Mysql, Quoting::Necessary, Some(b"\"\\N\"\n")),
        ];
        for &(fields, nulls, quoting, expected) in cases {
            let mut output = b"kept".to_vec();
            let result = emit_nullable_record_runtime(&mut output, Dialect::CSV, quoting, nulls, fields.to_vec());
            if let Some(expected) = expected {
                assert_eq!(result.expect("representable record"), fields.len());
                assert_eq!(output, [b"kept".as_slice(), expected].concat());
            } else {
                assert_eq!(result.expect_err("the field cannot be represented").kind(), ErrorKind::Encode);
                assert_eq!(output, b"kept");
            }
        }
    }

    fn emitted_record(dialect: Dialect, quoting: Quoting, fields: &[&[u8]]) -> (Vec<u8>, usize) {
        let mut output = Vec::new();
        let count = emit_record_runtime(&mut output, dialect, quoting, fields.iter().copied()).unwrap();
        (output, count)
    }

    fn emitted_nullable_record(dialect: Dialect, quoting: Quoting, nulls: Nulls, fields: &[Option<&[u8]>]) -> (Vec<u8>, usize) {
        let mut output = Vec::new();
        let count = emit_nullable_record_runtime(&mut output, dialect, quoting, nulls, fields.iter().copied()).unwrap();
        (output, count)
    }

    #[derive(Default)]
    struct TracingSink {
        bytes: Vec<u8>,
        truncations: Vec<usize>,
    }

    impl ByteSink for TracingSink {
        fn len(&self) -> usize {
            self.bytes.len()
        }

        fn reserve(&mut self, _additional: usize) {}

        fn push(&mut self, byte: u8) {
            self.bytes.push(byte);
        }

        fn extend(&mut self, bytes: &[u8]) {
            self.bytes.extend_from_slice(bytes);
        }

        fn truncate(&mut self, len: usize) {
            self.truncations.push(len);
            self.bytes.truncate(len);
        }
    }

    #[test]
    fn default_sink_unquoted_escaping_distinguishes_mysql_and_custom_markers() {
        let field = b"\0\x08\n\r\t\x1a\\;'";
        for (dialect, expected) in [
            (
                Dialect {
                    delimiter: b';',
                    quote: b'\'',
                    escape: Escape::Mysql,
                    ..Dialect::CSV
                },
                b"\\0\\b\\n\\r\\t\\Z\\\\\\;\\'".as_slice(),
            ),
            (
                Dialect {
                    delimiter: b';',
                    quote: b'\'',
                    escape: Escape::Unquoted(b'\\'),
                    ..Dialect::CSV
                },
                b"\0\x08\\\n\\\r\t\x1a\\\\\\;\\'".as_slice(),
            ),
        ] {
            let mut sink = TracingSink::default();
            write_unquoted_escaped_field(&mut sink, dialect, b'\\', field, false);
            assert_eq!(sink.bytes, expected);
        }
    }

    #[test]
    fn configured_direct_fields_preserve_first_field_quoting_and_empty_state() {
        let dialect = Dialect {
            delimiter: b';',
            comment: Some(b'#'),
            ..Dialect::CSV
        };
        let mut empty = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(
            &mut empty,
            super::DirectEncodeFormat::new(dialect, Quoting::Necessary, Nulls::Mysql),
        );
        visitor.write_field(b"").expect("single empty field");
        assert_eq!(visitor.finish(), 1);
        assert_eq!(empty, b"\"\"\n");
        for quoting in [Quoting::Necessary, Quoting::NonNumeric, Quoting::Never] {
            let format = super::DirectEncodeFormat::new(dialect, quoting, Nulls::Mysql);
            let mut output = Vec::new();
            let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut output, format);
            visitor.write_field(b"").expect("empty first field");
            visitor.write_field(b"value").expect("nonempty later field");
            assert_eq!(visitor.finish(), 2);
            assert_eq!(
                output,
                if quoting == Quoting::NonNumeric {
                    b"\"\";\"value\"\n".as_slice()
                } else {
                    b";value\n"
                }
            );
        }
        for quoting in [Quoting::Necessary, Quoting::NonNumeric] {
            let format = super::DirectEncodeFormat::new(dialect, quoting, Nulls::Mysql);
            let mut output = Vec::new();
            let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut output, format);
            visitor.write_field(b"#comment").expect("quoted first field");
            visitor.write_field(b"#later").expect("later field");
            assert_eq!(visitor.finish(), 2);
            assert_eq!(
                output,
                if quoting == Quoting::Necessary {
                    b"\"#comment\";#later\n".as_slice()
                } else {
                    b"\"#comment\";\"#later\"\n"
                }
            );
        }
        let format = super::DirectEncodeFormat::new(dialect, Quoting::Never, Nulls::Mysql);
        let mut output = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut output, format);
        visitor.write_field(b"ok").expect("first field");
        let error = visitor.write_field(b"\\N").expect_err("unquotable NULL marker");
        assert_eq!(error.kind(), ErrorKind::Encode);
        assert_eq!(error.location().field, 1);
    }

    #[test]
    #[cfg(any(test, feature = "multibyte"))]
    fn scalar_direct_fields_emit_multibyte_delimiters_under_non_numeric_quoting() {
        let dialect = Dialect {
            delimiter: b'|',
            delimiter_tail: Tail::of(b"||"),
            ..Dialect::CSV
        };
        let mut output = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(
            &mut output,
            super::DirectEncodeFormat::new(dialect, Quoting::NonNumeric, Nulls::None),
        );
        let mut first = itoa::Buffer::new();
        let mut second = itoa::Buffer::new();
        visitor
            .write_scalar_field(super::RenderedScalar::integer(&mut first, 12_i32))
            .expect("first number");
        visitor
            .write_scalar_field(super::RenderedScalar::integer(&mut second, -3_i32))
            .expect("second number");
        visitor.write_scalar_field(super::RenderedScalar::boolean(true)).expect("boolean");
        assert_eq!(visitor.finish(), 3);
        assert_eq!(output, b"12||-3||\"true\"\n");
    }

    #[test]
    fn configured_padding_errors_explain_why_unquoted_escaping_is_insufficient() {
        let dialect = Dialect {
            escape: Escape::Unquoted(b'\\'),
            padding: super::Padding::Trimmed,
            ..Dialect::CSV
        };
        let error = write_configured_field(&mut Vec::new(), dialect, Quoting::Necessary, Nulls::None, b" leading", true)
            .expect_err("escaping cannot preserve trimmed padding");
        assert_eq!(
            error.to_string(),
            "field has edge whitespace the format strips, and unquoted escaping cannot keep it"
        );
    }

    #[test]
    fn record_emission_matrix_has_exact_bytes_and_counts() {
        type Case<'a> = (Dialect, Quoting, &'a [&'a [u8]], &'a [u8], usize);

        let commented = Dialect {
            comment: Some(b'#'),
            ..Dialect::CSV
        };
        let crlf = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::CSV
        };
        let semicolon_ending = Dialect {
            record_ending: RecordEnding::Byte(b';'),
            ..Dialect::TSV
        };
        let numeric_commented = Dialect {
            comment: Some(b'1'),
            ..Dialect::CSV
        };
        let cases: &[Case<'_>] = &[
            (Dialect::CSV, Quoting::Necessary, &[], b"\n", 0),
            (Dialect::CSV, Quoting::Necessary, &[b"".as_slice()], b"\"\"\n", 1),
            (Dialect::CSV, Quoting::Necessary, &[b"".as_slice(), b""], b",\n", 2),
            (
                Dialect::CSV,
                Quoting::Necessary,
                &[b"a".as_slice(), b"b,c", b"d\"e"],
                b"a,\"b,c\",\"d\"\"e\"\n",
                3,
            ),
            (
                Dialect::TSV,
                Quoting::Necessary,
                &[b"a,b".as_slice(), b"x\ty"],
                b"a,b\t\"x\ty\"\n",
                2,
            ),
            (
                commented,
                Quoting::Necessary,
                &[b"#first".as_slice(), b"#second"],
                b"\"#first\",#second\n",
                2,
            ),
            (
                Dialect::CSV,
                Quoting::Necessary,
                &[b"first".as_slice(), b"\xEF\xBB\xBFsecond"],
                b"first,\xEF\xBB\xBFsecond\n",
                2,
            ),
            (
                Dialect::CSV,
                Quoting::NonNumeric,
                &[b"12".as_slice(), b"-1.5", b"text", b"1e3"],
                b"12,-1.5,\"text\",1e3\n",
                4,
            ),
            (numeric_commented, Quoting::NonNumeric, &[b"123".as_slice()], b"\"123\"\n", 1),
            (numeric_commented, Quoting::NonNumeric, &[b"0".as_slice(), b"123"], b"0,123\n", 2),
            (Dialect::CSV, Quoting::Always, &[b"a".as_slice(), b"b\"c"], b"\"a\",\"b\"\"c\"\n", 2),
            (Dialect::CSV, Quoting::Raw, &[b"a,b".as_slice(), b"c"], b"a,b,c\n", 2),
            (commented, Quoting::Never, &[b"ok".as_slice(), b"#later"], b"ok,#later\n", 2),
            (crlf, Quoting::Necessary, &[b"a".as_slice(), b"b"], b"a,b\r\n", 2),
            (semicolon_ending, Quoting::Raw, &[b"a".as_slice(), b"b"], b"a\tb;", 2),
        ];

        for &(dialect, quoting, fields, expected, expected_count) in cases {
            let (actual, count) = emitted_record(dialect, quoting, fields);
            assert_eq!(actual, expected, "{dialect:?} {quoting:?} {fields:?}");
            assert_eq!(count, expected_count, "{dialect:?} {quoting:?}");
        }
    }

    #[test]
    fn nullable_emission_distinguishes_null_from_empty() {
        type Case<'a> = (Nulls, Quoting, &'a [Option<&'a [u8]>], &'a [u8], usize);

        let cases: &[Case<'_>] = &[
            (Nulls::None, Quoting::Necessary, &[None], b"\"\"\n", 1),
            (Nulls::None, Quoting::NonNumeric, &[None], b"\"\"\n", 1),
            (Nulls::None, Quoting::Always, &[None], b"\"\"\n", 1),
            (Nulls::None, Quoting::Never, &[None], b"\n", 1),
            (Nulls::None, Quoting::Raw, &[None], b"\n", 1),
            (Nulls::None, Quoting::Necessary, &[Some(b"")], b"\"\"\n", 1),
            (Nulls::None, Quoting::Necessary, &[None, None], b",\n", 2),
            (Nulls::PostgresCsv, Quoting::Necessary, &[None], b"\n", 1),
            (Nulls::PostgresCsv, Quoting::Necessary, &[Some(b"")], b"\"\"\n", 1),
            (Nulls::PostgresCsv, Quoting::Necessary, &[None, Some(b"")], b",\"\"\n", 2),
            (
                Nulls::Mysql,
                Quoting::Necessary,
                &[None, Some(b"\\N"), Some(b"")],
                b"\\N,\"\\N\",\n",
                3,
            ),
        ];

        for &(nulls, quoting, fields, expected, expected_count) in cases {
            let (actual, count) = emitted_nullable_record(Dialect::CSV, quoting, nulls, fields);
            assert_eq!(actual, expected, "{nulls:?} {quoting:?} {fields:?}");
            assert_eq!(count, expected_count, "{nulls:?} {quoting:?}");
        }
    }

    #[test]
    fn direct_visitor_matches_record_framing_for_empty_and_multiple_fields() {
        let csv_format = super::DirectEncodeFormat::new(Dialect::CSV, Quoting::Necessary, Nulls::None);
        let mut untouched = b"prefix".to_vec();
        let visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut untouched, csv_format);
        assert_eq!(visitor.record_start, 6);
        assert_eq!(visitor.field_count, 0);
        assert!(!visitor.only_field_was_non_null_empty);
        assert_eq!(visitor.finish(), 0);
        assert_eq!(untouched, b"prefix\n");

        let mut empty = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut empty, csv_format);
        visitor.write_field(b"").unwrap();
        assert_eq!(visitor.finish(), 1);
        assert_eq!(empty, b"\"\"\n");

        let mut multiple = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut multiple, csv_format);
        visitor.write_field(b"a").unwrap();
        assert!(!visitor.only_field_was_non_null_empty);
        visitor.write_field(b"b,c").unwrap();
        assert!(!visitor.only_field_was_non_null_empty);
        assert_eq!(visitor.finish(), 2);
        assert_eq!(multiple, b"a,\"b,c\"\n");

        let mut later_empty = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut later_empty, csv_format);
        visitor.write_field(b"a").unwrap();
        assert!(!visitor.only_field_was_non_null_empty);
        visitor.write_field(b"").unwrap();
        assert!(!visitor.only_field_was_non_null_empty);
        assert_eq!(visitor.finish(), 2);
        assert_eq!(later_empty, b"a,\n");

        let mut null_none = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(&mut null_none, csv_format);
        visitor.write_null_field();
        assert_eq!(visitor.finish(), 1);
        assert_eq!(null_none, b"\"\"\n");

        for (quoting, expected) in [
            (Quoting::NonNumeric, b"\"\"\n".as_slice()),
            (Quoting::Always, b"\"\"\n"),
            (Quoting::Never, b"\n"),
            (Quoting::Raw, b"\n"),
        ] {
            let mut output = Vec::new();
            let mut visitor =
                DirectEncodeVisitor::<Dynamic, _>::new(&mut output, super::DirectEncodeFormat::new(Dialect::CSV, quoting, Nulls::None));
            visitor.write_null_field();
            assert_eq!(visitor.finish(), 1);
            assert_eq!(output, expected, "{quoting:?}");
        }

        let mut postgres_null = Vec::new();
        let mut visitor = DirectEncodeVisitor::<Dynamic, _>::new(
            &mut postgres_null,
            super::DirectEncodeFormat::new(Dialect::CSV, Quoting::Necessary, Nulls::PostgresCsv),
        );
        visitor.write_null_field();
        assert_eq!(visitor.finish(), 1);
        assert_eq!(postgres_null, b"\n");
    }

    #[test]
    fn static_csv_routing_does_not_capture_custom_formats() {
        struct Pipes;

        impl CsvFormat for Pipes {
            const OPTIONS: Option<FormatOptions> = Some(FormatOptions::CSV.delimiter(b'|').quote(b'\''));
        }

        let fields = [b"a,b".as_slice(), b"x|y", b"say 'hi'", b"\xC3\xA9"];

        let mut csv = Vec::new();
        let mut csv_visitor = DirectEncodeVisitor::<Csv, _>::new(
            &mut csv,
            super::DirectEncodeFormat::new(Dialect::CSV, Quoting::Necessary, Nulls::None),
        );
        for field in fields {
            csv_visitor.write_field(field).unwrap();
        }
        csv_visitor.finish();
        assert_eq!(csv, b"\"a,b\",x|y,say 'hi',\xC3\xA9\n");

        let custom = FormatOptions::CSV.delimiter(b'|').quote(b'\'');
        let mut pipes = Vec::new();
        let mut pipes_visitor = DirectEncodeVisitor::<Pipes, _>::new(
            &mut pipes,
            super::DirectEncodeFormat::new(custom.dialect, custom.quoting, custom.nulls),
        );
        for field in fields {
            pipes_visitor.write_field(field).unwrap();
        }
        pipes_visitor.finish();
        assert_eq!(pipes, b"a,b|'x|y'|'say ''hi'''|\xC3\xA9\n");
    }

    #[test]
    fn csv_swar_scan_covers_every_word_position_and_tail() {
        for width in 0..=200 {
            if cfg!(miri) && ![0, 1, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 199, 200].contains(&width) {
                continue;
            }
            let clean = vec![b'a'; width];
            assert!(!needs_csv_quotes(&clean, false), "plain width {width}");

            let non_ascii = vec![0xC3; width];
            assert!(!needs_csv_quotes(&non_ascii, false), "non-ASCII width {width}");

            for special in *b",\"\n\r" {
                for at in 0..width {
                    let mut field = clean.clone();
                    field[at] = special;
                    assert!(needs_csv_quotes(&field, false), "{special:?} at {at} of {width}");
                }
            }
        }

        assert!(needs_csv_quotes(b"\xEF\xBB\xBFvalue", true));
        assert!(!needs_csv_quotes(b"\xEF\xBB\xBFvalue", false));
    }

    #[test]
    fn csv_quoting_predicate_agrees_with_a_byte_scan_at_every_width() {
        // Bytes either side of each special one catch a word scan whose borrow
        // or carry reaches a neighbouring byte.
        const ALPHABET: [u8; 16] = [
            b',', b'"', b'\n', b'\r', b'+', b'-', b'!', b'#', b'\t', b'\x0E', 0, 0x7F, 0x80, 0xEF, 0xFF, b'a',
        ];
        fn expected(field: &[u8], is_first: bool) -> bool {
            (is_first && field.starts_with(b"\xEF\xBB\xBF")) || field.iter().any(|&byte| matches!(byte, b',' | b'"' | b'\n' | b'\r'))
        }

        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for width in 0..=4 * SIMD_QUOTING_SCAN_BYTES {
            if cfg!(miri) && ![0, 1, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256].contains(&width) {
                continue;
            }
            for round in 0..if cfg!(miri) { 8 } else { 64 } {
                let special_odds = 1 + round % 8;
                let field: Vec<u8> = (0..width)
                    .map(|_| {
                        let draw = next();
                        if draw % (4 * width as u64 + 1) < special_odds {
                            ALPHABET[(draw >> 8) as usize % 4]
                        } else if draw & 0x100 == 0 {
                            ALPHABET[4 + (draw >> 16) as usize % (ALPHABET.len() - 4)]
                        } else {
                            draw.to_le_bytes()[3]
                        }
                    })
                    .collect();
                for is_first in [false, true] {
                    assert_eq!(
                        needs_csv_quotes(&field, is_first),
                        expected(&field, is_first),
                        "{field:?} first={is_first}"
                    );
                    let mut marked = b"\xEF\xBB\xBF".to_vec();
                    marked.extend_from_slice(&field);
                    assert_eq!(
                        needs_csv_quotes(&marked, is_first),
                        expected(&marked, is_first),
                        "{marked:?} first={is_first}"
                    );
                }
            }
        }
    }

    const SCALAR_VALUES: usize = 15;

    fn encode_scalar_value<V: EncodeVisitor + ?Sized>(visitor: &mut V, which: usize) -> Result<(), Error> {
        match which {
            0 => true.encode_to(0, "v", visitor),
            1 => false.encode_to(0, "v", visitor),
            2 => 0_u8.encode_to(0, "v", visitor),
            3 => (-1_i32).encode_to(0, "v", visitor),
            4 => i64::MIN.encode_to(0, "v", visitor),
            5 => u128::MAX.encode_to(0, "v", visitor),
            6 => 4_500_000_u32.encode_to(0, "v", visitor),
            7 => 42.3601_f64.encode_to(0, "v", visitor),
            8 => (-71.0589_f64).encode_to(0, "v", visitor),
            9 => 1e30_f64.encode_to(0, "v", visitor),
            10 => 1.5e-7_f32.encode_to(0, "v", visitor),
            11 => (-0.0_f64).encode_to(0, "v", visitor),
            12 => f64::NAN.encode_to(0, "v", visitor),
            13 => f64::INFINITY.encode_to(0, "v", visitor),
            _ => f64::NEG_INFINITY.encode_to(0, "v", visitor),
        }
    }

    // Leaves `visit_scalar` at its default, which hands the rendered bytes
    // to `visit_field` as any other field: the reference framing.
    struct PlainFields<'visitor, V: ?Sized>(&'visitor mut V);

    impl<V: EncodeVisitor + ?Sized> EncodeVisitor for PlainFields<'_, V> {
        fn visit_field(&mut self, index: usize, name: &'static str, bytes: &[u8]) -> Result<(), Error> {
            self.0.visit_field(index, name, bytes)
        }
    }

    // Each value leads a record on its own and one followed by every other
    // value, so it is framed both as the first field and after it.
    fn frame_scalars<F: CsvFormat>(options: FormatOptions, plain: bool) -> Vec<Result<Vec<u8>, ErrorKind>> {
        let mut records = Vec::new();
        let format = super::DirectEncodeFormat::new(options.dialect, options.quoting, options.nulls);
        for first in 0..SCALAR_VALUES {
            for width in [1, SCALAR_VALUES] {
                let mut output = Vec::new();
                let mut visitor = DirectEncodeVisitor::<F, _>::new(&mut output, format);
                let written = (0..width).try_for_each(|offset| {
                    let which = (first + offset) % SCALAR_VALUES;
                    if plain {
                        encode_scalar_value(&mut PlainFields(&mut visitor), which)
                    } else {
                        encode_scalar_value(&mut visitor, which)
                    }
                });
                records.push(match written {
                    Ok(()) => {
                        visitor.finish();
                        Ok(output)
                    }
                    Err(error) => Err(error.kind()),
                });
            }
        }
        records
    }

    #[test]
    fn rendered_scalars_frame_like_plain_fields_under_every_dialect() {
        macro_rules! assert_agrees {
            ($($options:expr),+ $(,)?) => {$({
                struct Static;
                impl CsvFormat for Static {
                    const OPTIONS: Option<FormatOptions> = Some($options);
                }
                assert_eq!(
                    frame_scalars::<Static>($options, false),
                    frame_scalars::<Static>($options, true),
                    "{}",
                    stringify!($options)
                );
                assert_eq!(
                    frame_scalars::<Dynamic>($options, false),
                    frame_scalars::<Dynamic>($options, true),
                    "{} (dynamic)",
                    stringify!($options)
                );
            })+};
        }

        assert_agrees!(
            FormatOptions::CSV,
            FormatOptions::CSV.quoting(Quoting::NonNumeric),
            FormatOptions::CSV.quoting(Quoting::Always),
            FormatOptions::CSV.quoting(Quoting::Never),
            FormatOptions::CSV.quoting(Quoting::Raw),
            FormatOptions::TSV.quoting(Quoting::NonNumeric),
            FormatOptions::CSV.record_ending(RecordEnding::CrLf).quoting(Quoting::Always),
            FormatOptions::COMMENTED_CSV,
            FormatOptions::BACKSLASH_CSV.quoting(Quoting::Always),
            FormatOptions::POSTGRES_COPY_CSV.quoting(Quoting::NonNumeric),
            FormatOptions::CSV.nulls(Nulls::Mysql).quoting(Quoting::NonNumeric),
            FormatOptions::MYSQL,
            FormatOptions::MYSQL.quoting(Quoting::Always),
            FormatOptions::PYTHON_ESCAPED,
            // Each of these makes a byte of some rendered value structural.
            FormatOptions::CSV.delimiter(b'1').quoting(Quoting::Never),
            FormatOptions::CSV.delimiter(b'-').quoting(Quoting::NonNumeric),
            FormatOptions::CSV.delimiter(b'.'),
            FormatOptions::CSV.delimiter(b'e').quoting(Quoting::Never),
            FormatOptions::CSV.quote(b't').quoting(Quoting::Always),
            FormatOptions::CSV.quote(b'a').quoting(Quoting::NonNumeric),
            FormatOptions::CSV.quote(b'5'),
            FormatOptions::CSV.escape(Escape::Backslash(b'e')).quoting(Quoting::Always),
            FormatOptions::CSV.escape(Escape::Unquoted(b'5')).quoting(Quoting::Never),
            FormatOptions::CSV.record_ending(RecordEnding::Byte(b'0')),
            FormatOptions::CSV.comment(Some(b'-')),
            FormatOptions::CSV.comment(Some(b'N')).quoting(Quoting::Never),
        );
    }

    #[test]
    fn failed_record_emission_rolls_back_and_reports_exact_errors() {
        let mut output = b"prefix".to_vec();
        let error = emit_record_runtime(&mut output, Dialect::CSV, Quoting::Never, [b"ok".as_slice(), b"needs,quotes"])
            .expect_err("the second field requires quoting");
        assert_eq!(output, b"prefix");
        assert_eq!(error.kind(), ErrorKind::Encode);
        assert_eq!(error.to_string(), "field requires quoting");

        let mut mysql = b"prefix".to_vec();
        let error = emit_nullable_record_runtime(
            &mut mysql,
            Dialect::CSV,
            Quoting::Raw,
            Nulls::Mysql,
            [Some(b"ok".as_slice()), Some(b"\\N")],
        )
        .expect_err("a non-NULL MySQL marker cannot be emitted raw");
        assert_eq!(mysql, b"prefix");
        assert_eq!(
            error.to_string(),
            "a non-NULL MySQL \\N field requires quoting or unquoted escaping"
        );
    }

    #[test]
    fn literal_null_markers_follow_null_and_quoting_policies() {
        for nulls in [Nulls::None, Nulls::Mysql] {
            for quoting in [
                Quoting::Necessary,
                Quoting::NonNumeric,
                Quoting::Always,
                Quoting::Never,
                Quoting::Raw,
            ] {
                let mut output = Vec::new();
                let result = write_configured_field(&mut output, Dialect::CSV, quoting, nulls, b"\\N", true);
                if nulls == Nulls::Mysql && matches!(quoting, Quoting::Never | Quoting::Raw) {
                    assert_eq!(result.unwrap_err().kind(), ErrorKind::Encode);
                    assert_eq!(output, b"");
                } else {
                    result.unwrap();
                    let quoted = nulls == Nulls::Mysql || matches!(quoting, Quoting::NonNumeric | Quoting::Always);
                    assert_eq!(output, if quoted { b"\"\\N\"".as_slice() } else { b"\\N" });
                }
            }
        }
    }

    #[test]
    fn configured_fields_and_unquoted_escaping_are_exact() {
        let mut configured = Vec::new();
        write_configured_field(&mut configured, Dialect::CSV, Quoting::Necessary, Nulls::Mysql, b"\\N", true).unwrap();
        assert_eq!(configured, b"\"\\N\"");

        let mut postgres_empty = Vec::new();
        write_configured_field(&mut postgres_empty, Dialect::CSV, Quoting::Necessary, Nulls::PostgresCsv, b"", true).unwrap();
        assert_eq!(postgres_empty, b"\"\"");

        let mysql_dialect = Dialect {
            escape: Escape::Mysql,
            comment: Some(b'#'),
            ..Dialect::CSV
        };
        let mut marker = Vec::new();
        write_configured_field(&mut marker, mysql_dialect, Quoting::Necessary, Nulls::Mysql, b"\\N", true).unwrap();
        assert_eq!(marker, b"\\\\N");

        let hybrid_dialect = Dialect {
            escape: Escape::Unquoted(b'!'),
            ..Dialect::CSV
        };
        let mut hybrid_mysql = Vec::new();
        write_configured_field(&mut hybrid_mysql, hybrid_dialect, Quoting::Necessary, Nulls::Mysql, b"\\N", true).unwrap();
        assert_eq!(hybrid_mysql, b"!\\N");

        let mut hybrid_plain = Vec::new();
        write_configured_field(&mut hybrid_plain, hybrid_dialect, Quoting::Necessary, Nulls::None, b"\\N", true).unwrap();
        assert_eq!(hybrid_plain, b"\\N");

        let field = b"#\x00\x08\n\r\t\x1A\\,\"";
        let mut mysql = Vec::new();
        write_unquoted_escaped_field(&mut mysql, mysql_dialect, b'\\', field, true);
        let mysql_expected = *b"\\#\\0\\b\\n\\r\\t\\Z\\\\\\,\\\"";
        assert_eq!(mysql, mysql_expected);

        let python_dialect = Dialect {
            escape: Escape::Unquoted(b'\\'),
            comment: Some(b'#'),
            ..Dialect::CSV
        };
        let mut python = Vec::new();
        write_unquoted_escaped_field(&mut python, python_dialect, b'\\', field, true);
        let python_expected = [
            b'\\', b'#', 0, b'\x08', b'\\', b'\n', b'\\', b'\r', b'\t', b'\x1A', b'\\', b'\\', b'\\', b',', b'\\', b'"',
        ];
        assert_eq!(python, python_expected);

        let mut bom = Vec::new();
        write_unquoted_escaped_field(&mut bom, python_dialect, b'\\', b"\xEF\xBB\xBFvalue", true);
        assert_eq!(bom, b"\\\xEF\xBB\xBFvalue");

        let mut null = Vec::new();
        write_null(&mut null, Nulls::PostgresCsv);
        assert_eq!(null, b"");
        write_null(&mut null, Nulls::Mysql);
        assert_eq!(null, b"\\N");
    }

    #[test]
    fn quoted_writers_escape_leading_consecutive_and_embedded_bytes() {
        let mut csv = Vec::new();
        super::write_csv_necessary(&mut csv, b"\"a\"\"b", true);
        assert_eq!(csv, b"\"\"\"a\"\"\"\"b\"");

        let mut doubled = Vec::new();
        super::write_quoted(&mut doubled, Dialect::CSV, b"\"a\"\"b");
        assert_eq!(doubled, b"\"\"\"a\"\"\"\"b\"");

        let backslash = Dialect {
            escape: Escape::Backslash(b'\\'),
            ..Dialect::CSV
        };
        let mut escaped = Vec::new();
        super::write_quoted(&mut escaped, backslash, b"\"a\\b\"c");
        assert_eq!(escaped, b"\"\\\"a\\\\b\\\"c\"");
        let mut leading_escape = Vec::new();
        super::write_quoted(&mut leading_escape, backslash, b"\\a");
        assert_eq!(leading_escape, b"\"\\\\a\"");

        let mut unquoted = Vec::new();
        write_unquoted(&mut unquoted, Dialect::CSV, b"plain", true).unwrap();
        assert_eq!(unquoted, b"plain");
        assert_eq!(
            write_unquoted(&mut unquoted, Dialect::CSV, b"not,plain", false)
                .expect_err("comma requires quoting")
                .to_string(),
            "field requires quoting"
        );
    }

    #[test]
    fn separator_writers_emit_single_and_multibyte_tails() {
        let mut traced = TracingSink::default();
        let count = emit_record_runtime(&mut traced, Dialect::TSV, Quoting::Raw, [b"a".as_slice(), b"b"]).unwrap();
        assert_eq!(count, 2);
        assert_eq!(traced.bytes, b"a\tb\n");

        #[cfg(any(test, feature = "multibyte"))]
        {
            let dialect = Dialect {
                delimiter: b'|',
                record_ending: RecordEnding::Byte(b'<'),
                delimiter_tail: Tail::of(b"||"),
                ending_tail: Tail::of(b"<E>"),
                ..Dialect::CSV
            };
            let (output, count) = emitted_record(dialect, Quoting::Raw, &[b"a".as_slice(), b"b"]);
            assert_eq!(count, 2);
            assert_eq!(output, b"a||b<E>");
        }
    }

    #[test]
    fn record_field_writer_covers_every_quoting_policy() {
        assert_eq!(necessary_path(Dialect::CSV), NecessaryPath::Csv);
        assert_eq!(necessary_path(Dialect::TSV), NecessaryPath::General);
        assert_eq!(configured_path(Dialect::CSV, Nulls::None), ConfiguredPath::Plain);
        assert_eq!(configured_path(Dialect::CSV, Nulls::Mysql), ConfiguredPath::Configured);
        assert_eq!(configured_path(Dialect::MYSQL, Nulls::None), ConfiguredPath::Configured);

        let cases: &[(Quoting, &[u8], bool, &[u8])] = &[
            (Quoting::Necessary, b"a,b", true, b"\"a,b\""),
            (Quoting::NonNumeric, b"text", false, b"\"text\""),
            (Quoting::Always, b"a\"b", false, b"\"a\"\"b\""),
            (Quoting::Never, b"plain", false, b"plain"),
            (Quoting::Raw, b"a,b", false, b"a,b"),
        ];
        for &(quoting, field, is_first, expected) in cases {
            let mut output = Vec::new();
            write_record_field(&mut output, Dialect::CSV, quoting, field, is_first).unwrap();
            assert_eq!(output, expected, "{quoting:?}");
        }
    }

    #[test]
    fn field_count_validation_covers_every_policy() {
        let mut expected = None;
        validate_field_count(FieldCount::MatchFirst, &mut expected, 2).unwrap();
        assert_eq!(expected, Some(2));
        validate_field_count(FieldCount::MatchFirst, &mut expected, 2).unwrap();
        let error = validate_field_count(FieldCount::MatchFirst, &mut expected, 3).expect_err("later records must match the first");
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 3 });
        assert_eq!(error.location(), Location::UNKNOWN, "an emitter has no input position to report");
        validate_field_count(FieldCount::Flexible, &mut expected, 99).unwrap();
        validate_field_count(FieldCount::Exact(4), &mut expected, 4).unwrap();
    }

    #[test]
    fn numeric_scan_classification_and_quoting_boundaries_are_exact() {
        for field in [b"0".as_slice(), b"+.5", b"1.", b"-12.50"] {
            assert!(matches!(scan_numeric(field), NumericScan::Numeric), "{field:?}");
        }
        for field in [b"1e3".as_slice(), b"1..2", b"nan", b"infinity"] {
            assert!(matches!(scan_numeric(field), NumericScan::Fallback), "{field:?}");
        }
        for field in [b"".as_slice(), b"+", b"-", b".", b"12 3"] {
            assert!(matches!(scan_numeric(field), NumericScan::NotNumeric), "{field:?}");
        }

        let safe_short = [b'a'; super::SIMD_QUOTING_SCAN_BYTES - 1];
        let safe_long = [b'a'; super::SIMD_QUOTING_SCAN_BYTES];
        assert!(!needs_quotes(Dialect::CSV, &safe_short, false));
        assert!(!needs_quotes(Dialect::CSV, &safe_long, false));
        assert!(!super::needs_csv_quotes(&safe_short, false));
        assert!(!super::needs_csv_quotes(&safe_long, false));
        assert!(!needs_quotes_words(b',', b'"', b'\n', true, &safe_short));
        assert!(!needs_quotes_blocks(b',', b'"', b'\n', true, &safe_long));

        for special in *b",\"\n\r" {
            let mut short = safe_short;
            short[short.len() / 2] = special;
            assert!(needs_quotes(Dialect::CSV, &short, false), "{special:?}");
            assert!(super::needs_csv_quotes(&short, false), "{special:?}");

            let mut long = safe_long;
            long[long.len() - 1] = special;
            assert!(needs_quotes(Dialect::CSV, &long, false), "{special:?}");
            assert!(super::needs_csv_quotes(&long, false), "{special:?}");
        }

        for harmless_near_quote in *b"!#" {
            let mut field = safe_long;
            field[0] = harmless_near_quote;
            assert!(!needs_quotes(Dialect::CSV, &field, false));
        }

        let custom_ending = Dialect {
            record_ending: RecordEnding::Byte(b';'),
            ..Dialect::CSV
        };
        let mut short_cr = safe_short;
        short_cr[3] = b'\r';
        assert!(!needs_quotes(custom_ending, &short_cr, false));
        let mut long_cr = safe_long;
        long_cr[17] = b'\r';
        assert!(!needs_quotes(custom_ending, &long_cr, false));
        long_cr[17] = b';';
        assert!(needs_quotes(custom_ending, &long_cr, false));

        assert!(super::needs_csv_quotes(b"\xEF\xBB\xBFvalue", true));
        assert!(!super::needs_csv_quotes(b"\xEF\xBB\xBFvalue", false));

        assert_eq!(super::repeated_byte(0x55), 0x5555_5555_5555_5555);
        assert_ne!(super::zero_byte_mask(0), 0);
    }

    #[test]
    fn non_numeric_quoting_protects_numeric_structural_bytes() {
        for (marker, field) in [(b'.', b"1.25".as_slice()), (b'-', b"-12"), (b'+', b"+12"), (b'e', b"1e3")] {
            for comment in [false, true] {
                let format = if comment {
                    FormatOptions::CSV.comment(Some(marker))
                } else {
                    FormatOptions::CSV.delimiter(marker)
                }
                .quoting(Quoting::NonNumeric);
                let (actual, count) = emitted_record(super::write_dialect(format), format.quoting, &[field]);
                let quoted = !comment || field.first() == Some(&marker);
                let mut expected = Vec::new();
                if quoted {
                    expected.push(b'"');
                }
                expected.extend_from_slice(field);
                if quoted {
                    expected.push(b'"');
                }
                expected.push(b'\n');
                assert_eq!(count, 1);
                assert_eq!(actual, expected, "marker={marker}, comment={comment}");
            }
        }
    }

    #[test]
    fn dialect_writes_preserve_fields_across_simd_boundaries() {
        for escape in [Escape::DoubleQuote, Escape::Backslash(b'\\'), Escape::Mysql] {
            for (padding, base) in [
                FormatOptions::CSV,
                FormatOptions::CSV.initial_space(InitialSpace::Skip),
                FormatOptions::CSV.trim(Whitespace::ALL.unquoted_only()),
            ]
            .into_iter()
            .enumerate()
            {
                let format = base.escape(escape).quoting(if escape == Escape::Mysql {
                    Quoting::Never
                } else {
                    Quoting::Necessary
                });
                for len in 0..=72 {
                    let mut field = vec![b'x'; len];
                    for marker in *b"\"\\,\n\r" {
                        if let Some(last) = field.last_mut() {
                            *last = marker;
                        }
                        let mut output = Vec::new();
                        let result = emit_nullable_record_runtime(
                            &mut output,
                            super::write_dialect(format),
                            format.quoting,
                            Nulls::None,
                            [Some(&*field), Some(b"tail")],
                        );
                        if escape == Escape::Mysql && padding == 2 && !field.is_empty() && marker.is_ascii_whitespace() {
                            assert_eq!(result.unwrap_err().kind(), ErrorKind::Encode);
                            assert_eq!(output, [] as [u8; 0]);
                            continue;
                        }
                        let count = result.unwrap();
                        assert_eq!(count, 2);
                        let mut parser = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None)).unwrap();
                        let mut line = parser.next_line().unwrap().unwrap();
                        let record = line.record().unwrap();
                        assert_eq!(record.get(0), Some(field.as_slice()), "{escape:?}/{padding:?}/{len}/{marker}");
                        assert_eq!(record.get(1), Some(b"tail".as_slice()));
                        assert!(parser.next_line().unwrap().is_none());
                    }
                }
            }
        }
    }

    #[cfg(any(test, feature = "benchmarking"))]
    #[test]
    fn benchmarking_helpers_preserve_first_field_and_capacity_boundaries() {
        assert!(!super::benchmark_needs_quotes(RecordEnding::Newline, b"\xEF\xBB\xBFvalue"));
        assert_eq!(super::benchmark_quoted_capacity(b""), 2);
        assert_eq!(super::benchmark_quoted_capacity(b"abc"), 8);
        assert_eq!(super::benchmark_escape_double_quote(b"a\"b", 2), 12);
    }

    /// Reference oracle checking `is_numeric` directly against `f64::from_str`.
    ///
    /// Any drift between this oracle and `is_numeric` changes which fields
    /// `Quoting::NonNumeric` quotes.
    fn reference_is_numeric(field: &[u8]) -> bool {
        !field.is_empty() && str::from_utf8(field).is_ok_and(|field| field.parse::<f64>().is_ok())
    }

    /// Every awkward form `f64::from_str` is documented to accept or reject —
    /// leading `+`, `inf`/`infinity`/`nan` case-insensitively, exponents, a
    /// leading or trailing decimal point, empty, whitespace-padded, non-ASCII,
    /// and a digit string too large to represent finitely — must classify
    /// identically under the byte scan and the reference parse. This is the
    /// scan's fidelity requirement: it changes which fields get quoted if it
    /// ever disagrees.
    #[test]
    fn byte_scan_agrees_with_the_reference_parse_on_awkward_forms() {
        let cases: &[&[u8]] = &[
            b"",
            b"0",
            b"123",
            b"-123",
            b"+123",
            b"123.456",
            b"-123.456",
            b"+123.456",
            b"1.",
            b".5",
            b"-.5",
            b"+.5",
            b".",
            b"-.",
            b"+",
            b"-",
            b"1..2",
            b"1.2.3",
            b"1e10",
            b"1E10",
            b"1e-10",
            b"1e+10",
            b"-1e10",
            b"1e999",
            b"1e",
            b"e10",
            b"inf",
            b"Inf",
            b"INF",
            b"infinity",
            b"Infinity",
            b"INFINITY",
            b"-inf",
            b"+infinity",
            b"nan",
            b"NaN",
            b"NAN",
            b"-nan",
            b"infinityx",
            b"nanx",
            b"na",
            b" 123",
            b"123 ",
            b" 123 ",
            b"\t123",
            b"123\n",
            b"12_3",
            b"0x1p3",
            b"12,345",
            b"1,000.5",
            b"Boston",
            b"true",
            b"false",
            b"null",
            b"NULL",
            b"a",
            b"\xE2\x82\xAC", // "€", multi-byte UTF-8
            b"1\xE2\x82\xAC2",
            b"\xFF\xFE", // invalid UTF-8
            b"123\x00456",
            b"00000",
            b"00000.00000",
            &[b'9'; 400],
            &[b'0'; 400],
        ];
        for field in cases {
            assert_eq!(
                is_numeric(field),
                reference_is_numeric(field),
                "byte scan disagreed with the reference parse on {field:?}"
            );
        }
    }

    /// Differential check over deterministic generated byte strings drawn from
    /// float-literal characters so `is_numeric` agrees with
    /// `reference_is_numeric` without filesystem corpus state or per-case heap
    /// allocation.
    #[test]
    fn byte_scan_agrees_with_the_reference_parse_under_fuzzing() {
        const ALPHABET: &[u8] = b"0123456789+-.eEiInNfFaAyY xX_,\0";
        let cases = if cfg!(miri) { 256 } else { 4096 };
        let mut state = 0xD1B5_4A32_D192_ED03_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let alphabet_len = u64::try_from(ALPHABET.len()).expect("alphabet length fits in u64");
        let mut field = Vec::with_capacity(24);
        for _ in 0..cases {
            field.clear();
            let len = usize::try_from(next() % 25).expect("remainder fits in usize");
            for _ in 0..len {
                let index = usize::try_from(next() % alphabet_len).expect("remainder fits in usize");
                field.push(ALPHABET[index]);
            }
            assert_eq!(
                is_numeric(&field),
                reference_is_numeric(&field),
                "byte scan disagreed with the reference parse on {field:?}"
            );
        }
    }

    #[test]
    fn csv_initial_reservation_caps_inflated_size_hint_lower_bounds() {
        struct InflatedHintIter<I> {
            inner: I,
            hint_lower: usize,
        }

        impl<I: Iterator> Iterator for InflatedHintIter<I> {
            type Item = I::Item;

            fn next(&mut self) -> Option<Self::Item> {
                self.inner.next()
            }

            fn size_hint(&self) -> (usize, Option<usize>) {
                (self.hint_lower, None)
            }
        }

        #[derive(Default)]
        struct ReserveRecorder {
            bytes: Vec<u8>,
            reserved: Vec<usize>,
        }

        impl ByteSink for ReserveRecorder {
            fn len(&self) -> usize {
                self.bytes.len()
            }

            fn reserve(&mut self, additional: usize) {
                self.reserved.push(additional);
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

        let fields = [b"alpha".as_slice(), b"beta"];
        for (hint_lower, expected_reserve) in [
            (1, 64),
            (10, 160),
            (
                super::MAX_SPECULATIVE_RECORD_RESERVE_BYTES,
                super::MAX_SPECULATIVE_RECORD_RESERVE_BYTES,
            ),
            (usize::MAX, super::MAX_SPECULATIVE_RECORD_RESERVE_BYTES),
        ] {
            let mut sink = ReserveRecorder::default();
            let iter = InflatedHintIter {
                inner: fields.into_iter(),
                hint_lower,
            };
            assert_eq!(emit_record_runtime(&mut sink, Dialect::CSV, Quoting::Necessary, iter).unwrap(), 2);
            assert_eq!(sink.bytes, b"alpha,beta\n");
            assert_eq!(sink.reserved, [expected_reserve]);
        }

        for hint_lower in [usize::MAX / 2, usize::MAX] {
            let mut output = Vec::new();
            let iter = InflatedHintIter {
                inner: fields.into_iter(),
                hint_lower,
            };
            assert_eq!(emit_record_runtime(&mut output, Dialect::CSV, Quoting::Necessary, iter).unwrap(), 2);
            assert_eq!(output, b"alpha,beta\n");
            assert!(
                output.capacity() <= super::MAX_SPECULATIVE_RECORD_RESERVE_BYTES,
                "capacity {} exceeded speculative cap {}",
                output.capacity(),
                super::MAX_SPECULATIVE_RECORD_RESERVE_BYTES
            );
        }
    }
}
