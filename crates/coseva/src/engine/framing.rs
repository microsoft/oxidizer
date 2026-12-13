// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Record framing: skipping, trimming, and physical record reads.

#[cfg(test)]
use core::cell::Cell;
use core::num::NonZeroUsize;
use core::ops::Range;

use coseva_unsafe::storage::RecordStorage;

#[cfg(any(test, feature = "index"))]
use super::NO_OFFSET;
use super::{Engine, ResumeState, mysql_unescape_byte, presize_owned};
use crate::config::{BlankRecords, Escape, FieldCount, Limits, Nulls, RecordEnding, Syntax, Whitespace};
use crate::error::{Error, ErrorKind};
use crate::format::{CsvFormat, Dynamic};
use crate::record::Record;
#[cfg(any(test, feature = "index"))]
use crate::search::find2;
use crate::search::{find1, find1_near, find3_near};
use crate::span::Span;
#[cfg(test)]
mod remediation_tests;
#[cfg(test)]
mod survivor_tests;

type PhysicalStorageParser = fn(&mut Engine, &[u8], &mut RecordStorage, usize, bool) -> Result<(), Error>;

/// Outcome of a speculative direct-owned record read attempt.
#[derive(Debug, Eq, PartialEq)]
enum DirectReadOutcome {
    /// One complete record was decoded into `output` and the cursor advanced.
    Committed,
    /// The record could not be certified by the direct scan; fall back to the
    /// spans-based parser with the cursor unchanged.
    Fallback,
}

// Test-only override of `Span::MAX_OFFSET`, so a unit test can exercise the
// `Engine::parse_positioned_record` guard below without allocating a real
// gigabyte-scale buffer to reach it. Production code always reads
// `Span::MAX_OFFSET` directly; this seam only exists under `#[cfg(test)]`.
#[cfg(test)]
std::thread_local! {
    pub(super) static TEST_MAX_OFFSET: Cell<Option<usize>> = const { Cell::new(None) };
    static TRIM_FIELD_VISITS: Cell<usize> = const { Cell::new(0) };
}

#[inline]
fn max_offset() -> usize {
    #[cfg(test)]
    {
        TEST_MAX_OFFSET.with(Cell::get).unwrap_or(Span::MAX_OFFSET)
    }
    #[cfg(not(test))]
    {
        Span::MAX_OFFSET
    }
}

/// Heuristic speculative scan budget shared by [`Engine::try_read_general_direct`]
/// and [`Engine::try_read_general_mysql_direct`].
///
/// This caps speculative direct-owned work before declining a record and
/// retrying through the spans-based parser; it does not limit accepted record
/// size. Both readers run only under [`Limits::DEFAULT`], so any record within
/// this bound cannot breach default record, field, or field-count limits.
///
/// Both readers require the complete record ending (`\n` or `\r\n`) to fit
/// within `DIRECT_READ_MAX_BYTES` without inspecting past the budget.
const DIRECT_READ_MAX_BYTES: usize = 4 * 1024;

const _: () = assert!(
    DIRECT_READ_MAX_BYTES < Limits::DEFAULT.max_fields
        && DIRECT_READ_MAX_BYTES < Limits::DEFAULT.max_field_bytes
        && DIRECT_READ_MAX_BYTES < Limits::DEFAULT.max_record_bytes,
    "a direct-read record must stay below every default limit"
);

/// The longest record, terminator included, that
/// [`Engine::frame_plain_record`] steps over without the full parser.
///
/// Framing is offered only under [`Limits::DEFAULT`], and a record this short
/// cannot break any of them: it holds fewer bytes than any field or record
/// limit and fewer fields than the field limit.
#[cfg(any(test, feature = "index"))]
const PLAIN_FRAME_BYTES: usize = 4 * 1024;

#[cfg(any(test, feature = "index"))]
const _: () = assert!(
    PLAIN_FRAME_BYTES < Limits::DEFAULT.max_fields
        && PLAIN_FRAME_BYTES < Limits::DEFAULT.max_field_bytes
        && PLAIN_FRAME_BYTES < Limits::DEFAULT.max_record_bytes,
    "a framed record must be too short to breach any default limit"
);

impl Engine {
    // gamma::skip(fn_value.some, reason = "fabricating an ending width at a non-ending byte prevents the framing cursor from advancing to a real boundary and makes ignored-record loops unbounded")
    fn record_ending_width_at(&self, input: &[u8], at: usize) -> Option<NonZeroUsize> {
        match self.dialect.record_ending {
            // gamma::skip(match_guard.always_true, reason = "accepting every byte as LF makes blank-line skipping walk the full input as zero-field records")
            // gamma::skip(match_guard.negate, reason = "inverting the LF guard makes blank-line skipping consume non-newline input without a framing boundary")
            // gamma::skip(relational.eq_to_ne, reason = "treating non-LF bytes as LF makes blank-line skipping advance indefinitely across widening windows")
            // gamma::skip(option.some_to_none, reason = "removing the confirmed LF width leaves the ignored-record fixed-point loop unable to advance")
            RecordEnding::Newline if
            // #[gamma::skip(match_guard.always_true, reason = "interrupted campaign: timeout or out of memory")]
            input.get(at) == Some(&b'\n') => {
                // gamma::skip(literal.int_decrement, reason = "a zero-width LF ending leaves skip_blank_lines on the same byte forever")
                NonZeroUsize::new(
                // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                1)
            }
            // gamma::skip(match_guard.always_true, reason = "accepting every two-byte window as CRLF makes blank-line skipping consume arbitrary input as framing")
            // gamma::skip(match_guard.negate, reason = "inverting CRLF confirmation advances over non-endings and repeatedly reparses the remaining window")
            // gamma::skip(relational.eq_to_ne, reason = "treating non-CRLF pairs as endings makes ignored-record skipping consume the window without valid boundaries")
            // gamma::skip(option.some_to_none, reason = "removing the confirmed CRLF match prevents the ignored-record loop from reaching its next record")
            RecordEnding::Newline | RecordEnding::CrLf
                if
                // #[gamma::skip(match_guard.always_true, match_guard.negate, relational.eq_to_ne, reason = "interrupted campaign: timeout or out of memory")]
                // #[gamma::skip(option.some_to_none, reason = "interrupted campaign: timeout or out of memory")]
                input.get(at..at + 2) ==
                Some(b"\r\n") =>
            {
                // gamma::skip(literal.int_to_zero, reason = "a zero-width CRLF ending leaves skip_blank_lines on the same byte forever")
                NonZeroUsize::new(2)
            }
            RecordEnding::Byte(byte) if input.get(at) == Some(&byte) => {
                let tail = self.dialect.ending_tail();
                tail.confirms(&input[at + 1..])
                    .then(|| NonZeroUsize::new(tail.width()))
                    .flatten()
            }
            // gamma::skip(option.none_to_some, reason = "inventing an ending width for an unconfirmed lead byte makes ignored-record skipping advance through arbitrary input until resource limits are hit")
            RecordEnding::Newline | RecordEnding::CrLf | RecordEnding::Byte(_) => None,
        }
    }

    // gamma::skip(fn_value.some, reason = "fabricating a record end when no confirmed ending exists makes comment resumption report progress without consuming a boundary and grows the streaming window without bound")
    // #[gamma::skip(parameter.default_shadow, reason = "interrupted campaign: timeout or out of memory")]
    pub(super) fn find_record_ending(&self, input: &[u8], start: usize) -> Option<usize> {
        let lead = self.dialect.record_ending.byte();
        let tail = self.dialect.ending_tail();
        let mut search_start = start;
        loop {
            let remaining = input.get(search_start..)?;
            let relative = find1(lead, remaining)?;
            let at = search_start + relative;
            let confirmed = match self.dialect.record_ending {
                RecordEnding::Newline => true,
                RecordEnding::CrLf => at > start && input[at - 1] == b'\r',
                RecordEnding::Byte(_) => tail.confirms(&input[at + 1..]),
            };
            if confirmed {
                return Some(at + tail.width());
            }
            // gamma::skip(stmt.delete_assign, reason = "not advancing past a rejected ending lead repeats the same search result forever")
            // gamma::skip(arith.add_to_mul, reason = "multiplying the rejected lead by one does not advance the search cursor, so the same candidate is retried forever")
            // gamma::skip(arith.add_to_sub, reason = "moving backward from a rejected ending lead repeatedly rediscovers that lead and prevents framing progress")
            // gamma::skip(assign_value.default, reason = "resetting the search cursor to zero makes every rejected lead restart the scan and prevents completion")
            // gamma::skip(literal.int_decrement, reason = "a zero cursor increment retries the rejected ending lead forever")
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(arith.add_to_mul, reason = "interrupted campaign: timeout or out of memory")]
            search_start =
            // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
            at +
            1;
        }
    }

    fn skip_blank_lines(&mut self, input: &[u8]) {
        if self.blank_records != BlankRecords::Skip {
            return;
        }
        while let Some(width) = self.record_ending_width_at(input, self.location) {
            // gamma::skip(assign.add_to_sub, reason = "moving the framing cursor backward after a blank line repeatedly rediscovers the same ending and expands work without bound")
            // gamma::skip(stmt.delete_assign, reason = "not consuming a confirmed blank-line ending leaves the loop on the same byte forever")
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.location += width.get();
        }
    }

    pub(super) fn skip_ignored_records(&mut self, input: &[u8]) {
        if !self.resume.ignored && self.resume.record_start <= input.len() {
            // A retry can rewind before already skipped comments or blanks.
            self.location = self.location.max(self.resume.record_start);
        }
        let mut skipped = self.resume.ignored;
        loop {
            let before = self.location;
            self.skip_comments(input);
            self.skip_blank_lines(input);
            // gamma::skip(cond.always_false, reason = "removing the fixed-point exit keeps ignored-record skipping in an unconditional loop after progress stops")
            // gamma::skip(cond.negate, reason = "inverting the fixed-point check continues precisely when no cursor progress occurred")
            // gamma::skip(relational.eq_to_ne, reason = "breaking on progress and continuing on no progress leaves the loop spinning at an unchanged cursor")
            if
            // #[gamma::skip(cond.always_false, cond.negate, relational.eq_to_ne, reason = "interrupted campaign: timeout or out of memory")]
            self.location == before {
                // gamma::skip(loop.break_to_continue, reason = "continuing at the ignored-record fixed point retries the same no-progress iteration forever")
                // gamma::skip(loop.delete_break, reason = "deleting the fixed-point break leaves ignored-record skipping in a no-progress loop")
                // #[gamma::skip(loop.break_to_continue, loop.delete_break, reason = "interrupted campaign: timeout or out of memory")]
                break;
            }
            skipped = true;
        }
        if skipped && !self.resume.ignored {
            self.resume = ResumeState::fresh(self.location);
        }
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "measured: making the record path generic over the format perturbs LLVM's inlining order and spills this callee out of the hot loop, costing ~5% of parsing instructions"
    )]
    fn trim_spans(&mut self, input: &[u8], header: bool) {
        if self.trim.applies_to_scope(header) {
            self.spans.trim_ascii_where(input, |quoted| {
                #[cfg(test)]
                TRIM_FIELD_VISITS.set(TRIM_FIELD_VISITS.get() + 1);
                self.trim.applies(header, quoted)
            });
        }
    }

    /// Parse one physical record into `self.spans`/`self.scratch`.
    ///
    /// Returns the record byte range and index without borrowing the parser, so
    /// callers that own the input buffer can build a [`Record`] themselves.
    pub(super) fn fill_record_spans<F: CsvFormat>(&mut self, input: &[u8], header: bool) -> Result<Option<(Range<usize>, u64)>, Error> {
        if self.failed {
            return Err(self.error(input, ErrorKind::ParserFailed, self.location));
        }
        if self.skips_records {
            self.skip_ignored_records(input);
        }
        if self.location == input.len() {
            return Ok(None);
        }
        self.parse_positioned_record::<F>(input, header).map(Some)
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    pub(super) fn try_begin_spans(&mut self, input: &[u8]) -> bool {
        self.spans.begin(input, max_offset())
    }

    #[inline]
    pub(super) fn begin_spans(&mut self, input: &[u8]) -> Result<(), Error> {
        let limit = max_offset();
        if !self.spans.begin(input, limit) {
            return Err(self.location_overflow_error(input, limit));
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn location_overflow_error(&mut self, input: &[u8], limit: usize) -> Error {
        self.failed = true;
        let location = self.location(input);
        Error::detailed(
            ErrorKind::LocationOverflow,
            alloc::format!("input length {} exceeds maximum span offset {limit}", input.len()),
        )
        .at(location)
    }

    /// Parse the record already known to start at the current offset.
    ///
    /// The caller must have established that a record is there, which lets the
    /// cursor views skip the failure, comment, and end-of-input checks that
    /// positioning already performed.
    #[inline]
    pub(super) fn parse_positioned_record<F: CsvFormat>(&mut self, input: &[u8], header: bool) -> Result<(Range<usize>, u64), Error> {
        // `Span` packs its source and NULL flags into the high bits of each
        // offset, so a buffer longer than `Span::MAX_OFFSET` would produce
        // spans whose offsets alias a flag. Rejecting the buffer once per
        // record is the only check needed: every span this parser builds points
        // into `input` or into `scratch`, and `scratch` is cleared per record
        // and never grows beyond the record's own bytes. On 64-bit targets the
        // bound exceeds any possible allocation and the branch never taken.
        // `max_offset()` is `Span::MAX_OFFSET` outside tests; see its
        // definition above for the seam that lets a test shrink it.
        self.begin_spans(input)?;
        let record_start = self.location;
        if let Err(error) = self.parse_record::<F>(input, record_start, header) {
            self.failed = true;
            // gamma::skip(result.err_to_ok, reason = "turning a parse failure into a successful zero range leaves callers retrying the same malformed record without cursor progress")
            return Err(error);
        }
        self.trim_spans(input, header);
        let record_end = self.location;
        let index = self.record_index;
        self.record_index += 1;
        Ok((record_start..record_end, index))
    }

    /// Whether [`Self::frame_plain_record`] may run for this format at all.
    ///
    /// The specialized whole-record parser is offered only for a named
    /// single-byte dialect under default limits, a flexible field count, and
    /// no trimming, NULL, or blank-record policy, which are exactly the
    /// settings under which a record's extent is all its parse decides. Every
    /// such dialect ends records at a line feed and escapes only inside
    /// quotes. The test suite's oracle knob turns framing off with the kernel.
    #[cfg(any(test, feature = "index"))]
    #[inline]
    fn frames_plain_records<F: CsvFormat>(&self) -> bool {
        self.owned_parser.is_some() && self.fmt_plain_kernel::<F>()
    }

    /// Step over the current record without splitting it into fields.
    ///
    /// Returns `false`, with nothing moved, for any record this cannot frame
    /// exactly as the parser would: one that contains a quote, runs past
    /// [`PLAIN_FRAME_BYTES`], or ends without a line feed, and every record of
    /// a format [`Self::frames_plain_records`] rules out. Such a record is then
    /// left for [`Self::materialize_full`], which reports its errors.
    ///
    /// A framed record leaves the cursor exactly where a full parse would,
    /// including the line-feed fold and the record count, but keeps the
    /// record unmaterialized, so any later view parses it again.
    #[cfg(any(test, feature = "index"))]
    pub(super) fn frame_plain_record<F: CsvFormat>(&mut self, input: &[u8]) -> Result<bool, Error> {
        let start = self.location;
        if start != self.cursor_start || self.cursor_end != NO_OFFSET || !self.frames_plain_records::<F>() {
            return Ok(false);
        }
        let quote = self.fmt_quote::<F>();
        let scan_end = input.len().min(start.saturating_add(PLAIN_FRAME_BYTES));
        let slice = &input[start..scan_end];
        match find2(b'\n', quote, slice) {
            Some(rel) if slice[rel] == b'\n' => {
                self.begin_spans(input)?;
                self.location = start + rel + 1;
                self.note_terminated();
                self.fold_plain_record_terminator(start, true, b'\n');
                self.record_index += 1;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn next_physical_record<'a>(&'a mut self, input: &'a [u8], header: bool) -> Result<Option<Record<'a>>, Error> {
        let Some((range, index)) = self.fill_record_spans::<Dynamic>(input, header)? else {
            return Ok(None);
        };
        Ok(Some(
            Record::new(self.spans.resolved(input), range, index).with_null_aware(!header && self.nulls != Nulls::None),
        ))
    }

    pub(super) fn read_physical_storage<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        header: bool,
    ) -> Result<bool, Error> {
        self.read_physical_storage_mode::<F, false>(input, output, header)
    }

    pub(super) fn read_physical_text_storage<F: CsvFormat>(&mut self, input: &[u8], output: &mut RecordStorage) -> Result<bool, Error> {
        self.read_physical_storage_mode::<F, true>(input, output, false)
    }

    fn read_physical_storage_mode<F: CsvFormat, const CERTIFY_ASCII: bool>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        header: bool,
    ) -> Result<bool, Error> {
        if self.fmt_general_parsing::<F>() {
            #[cfg(target_arch = "x86_64")]
            if self.can_read_general_plain() {
                if self.skips_records {
                    self.skip_ignored_records(input);
                }
                let leading_quote = self.syntax.quoting_enabled() && input.get(self.location) == Some(&self.dialect.quote);
                if !leading_quote && self.try_read_general_plain::<F, CERTIFY_ASCII>(input, output, header) {
                    return Ok(true);
                }
            }
            return self.read_physical_storage_general(input, output, header);
        }
        if self.failed {
            return Err(self.error(input, ErrorKind::ParserFailed, self.location));
        }
        if self.skips_records {
            self.skip_ignored_records(input);
        }
        if self.location == input.len() {
            return Ok(false);
        }

        let record_start = self.location;
        output.clear_fields();
        // Only a caller that supplies a brand new record every time needs the
        // pre-sizing, and only such a caller can teach the hint anything, so
        // both halves are gated on the same one-compare test.
        let unallocated = output.is_unallocated();
        if unallocated {
            presize_owned(output, self.owned_hint);
        }
        let parse: PhysicalStorageParser = const {
            if CERTIFY_ASCII {
                Self::parse_owned_text_record::<F>
            } else {
                Self::parse_owned_record::<F>
            }
        };
        let parsed = parse(self, input, output, record_start, header);
        if let Err(error) = parsed {
            self.failed = true;
            output.invalidate_source_metadata();
            return Err(error);
        }
        if self.trim.applies_to_scope(header) {
            output.trim_fields_ascii();
        }
        output.set_null_aware(!header && self.nulls != Nulls::None);
        let record_end = self.location;
        output.set_location(record_start..record_end, self.record_index);
        self.record_index += 1;
        if unallocated {
            let bounded_hint = |previous: usize, current: usize| {
                if previous > current.saturating_mul(8) {
                    current
                } else {
                    previous.max(current)
                }
            };
            self.owned_hint = (
                bounded_hint(self.owned_hint.0, output.len()),
                bounded_hint(self.owned_hint.1, output.bytes_len()),
            );
        }
        Ok(true)
    }

    #[inline]
    fn finish_general_direct(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        end: usize,
        null_aware: bool,
        lines: u64,
    ) {
        self.location = end;
        if end == input.len() {
            self.note_terminated();
        }
        self.fold_record_lines(record_start, lines);
        output.set_null_aware(null_aware);
        output.set_location(record_start..end, self.record_index);
        self.record_index += 1;
    }

    #[inline]
    fn try_scan_general_direct_quoted(
        input: &[u8],
        output: &mut RecordStorage,
        pos: usize,
        limit_end: usize,
        quote: u8,
        trim_quoted: bool,
    ) -> Option<usize> {
        let content_start = pos + 1;
        let mut scan = content_start;
        while scan < limit_end {
            let b = input[scan];
            if b == quote {
                // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                break;
            }
            if b == b'\n' || b == b'\r' {
                return None;
            }
            // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            scan += 1;
        }
        if scan >= limit_end {
            return None;
        }
        let next = scan + 1;
        if next < limit_end && input[next] == quote {
            return None;
        }
        let field = &input[content_start..scan];
        output.append_field(if trim_quoted { field.trim_ascii() } else { field });
        (next < limit_end).then_some(next)
    }

    #[inline]
    fn can_read_general_direct(&self, input: &[u8]) -> bool {
        #[cfg(test)]
        if self.force_general_parser {
            return false;
        }
        !self.failed
            && !self.windowed
            && self.dialect.comment.is_none()
            && self.blank_records == BlankRecords::Preserve
            && self.nulls == Nulls::None
            && self.field_count == FieldCount::Flexible
            && self.limits == Limits::DEFAULT
            && self.dialect.record_ending == RecordEnding::Newline
            && self.dialect.escape == Escape::DoubleQuote
            && !self.skip_initial_space
            && self.syntax == Syntax::Strict
            && input.len() <= max_offset()
    }

    #[inline]
    fn general_direct_line_end(input: &[u8], at: usize, limit_end: usize) -> Option<usize> {
        if input[at] == b'\n' {
            Some(at + 1)
        } else if input[at] == b'\r' && at + 1 < limit_end && input[at + 1] == b'\n' {
            Some(at + 2)
        } else {
            // #[gamma::skip(option.none_to_some, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
            None
        }
    }

    #[inline]
    fn matches_general_delim(input: &[u8], at: usize, lead: u8, tail: &[u8]) -> bool {
        input[at] == lead
            // #[gamma::skip(logical.or_remove_left, reason = "after input[at] succeeds, an empty tail always equals the valid empty slice at at + 1")]
            && (tail.is_empty()
                || input
                    .get(at + 1..at + 1 + tail.len())
                    .is_some_and(|s| s == tail))
    }

    fn try_read_general_direct(&mut self, input: &[u8], output: &mut RecordStorage, header: bool) -> DirectReadOutcome {
        if !self.can_read_general_direct(input) {
            return DirectReadOutcome::Fallback;
        }
        let record_start = self.location;
        if record_start >= input.len() {
            return DirectReadOutcome::Fallback;
        }
        let limit_end = input.len().min(record_start.saturating_add(DIRECT_READ_MAX_BYTES));
        let quote = self.dialect.quote;
        let delim_lead = self.dialect.delimiter;
        let delim_tail = self.dialect.delimiter_tail();
        let delim_tail = delim_tail.as_slice();
        // #[gamma::skip(arith.add_to_sub, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
        let delim_len = 1 + delim_tail.len();
        let trim_unquoted = self.trim.applies(header, false);
        let trim_quoted = self.trim.applies(header, true);

        output.clear_fields();
        let mut pos = record_start;
        // #[gamma::skip(bool_expr.negate, reason = "this loop exits only through return; its never-valued result is never negated")]
        loop {
            if pos >= limit_end {
                output.clear_fields();
                return DirectReadOutcome::Fallback;
            }
            if input[pos] == quote {
                let Some(next) = Self::try_scan_general_direct_quoted(input, output, pos, limit_end, quote, trim_quoted) else {
                    output.clear_fields();
                    return DirectReadOutcome::Fallback;
                };
                pos = next;
                if Self::matches_general_delim(input, pos, delim_lead, delim_tail) {
                    pos += delim_len;
                    continue;
                }
                let Some(end) = Self::general_direct_line_end(input, pos, limit_end) else {
                    output.clear_fields();
                    return DirectReadOutcome::Fallback;
                };
                self.finish_general_direct(input, output, record_start, end, false, 1);
                return DirectReadOutcome::Committed;
            }

            let field_start = pos;
            loop {
                if pos >= limit_end {
                    output.clear_fields();
                    return DirectReadOutcome::Fallback;
                }
                let b = input[pos];
                if Self::matches_general_delim(input, pos, delim_lead, delim_tail) {
                    let field = &input[field_start..pos];
                    output.append_field(if trim_unquoted { field.trim_ascii() } else { field });
                    // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                    pos += delim_len;
                    break;
                }
                if b == quote {
                    output.clear_fields();
                    return DirectReadOutcome::Fallback;
                }
                if b == b'\n' || b == b'\r' {
                    let Some(end) = Self::general_direct_line_end(input, pos, limit_end) else {
                        output.clear_fields();
                        return DirectReadOutcome::Fallback;
                    };
                    let field = &input[field_start..pos];
                    output.append_field(if trim_unquoted { field.trim_ascii() } else { field });
                    self.finish_general_direct(input, output, record_start, end, false, 1);
                    return DirectReadOutcome::Committed;
                }
                // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                pos += 1;
            }
        }
    }

    /// Decode one MySQL-escaped field from `input[field_start..field_end]` into
    /// `output`, starting from its first backslash at `esc`.
    ///
    /// Callers guarantee that every backslash in `input[field_start..field_end]`
    /// is followed by its escaped byte within the slice (complete escape pairs
    /// only); incomplete trailing escapes are declined before calling this.
    #[inline]
    fn append_mysql_escaped_field(
        output: &mut RecordStorage,
        input: &[u8],
        field_start: usize,
        field_end: usize,
        esc: usize,
        null_aware: bool,
    ) {
        if null_aware && field_end - field_start == 2 && input[field_start + 1] == b'N' {
            output.append_null_field();
            return;
        }
        output.extend_bytes(&input[field_start..esc]);
        let mut cursor = esc;
        let mut seg_start = esc;
        while let Some(r) = find1_near(
            b'\\',
            &input[
                // #[gamma::skip(range.exclusive_to_inclusive, tag = "equivalent", reason = "the sole caller ends fields at a non-backslash delimiter, LF, or stripped CR; including that one readable non-backslash cannot change a search result, output, allocation, or number of searches")]
                cursor..{
                    field_end
                }
            ],
        ) {
            let bs = cursor + r;
            debug_assert!(bs + 1 < field_end, "direct MySQL scanner only commits complete escape pairs");
            output.extend_bytes(&input[seg_start..bs]);
            output.push_byte(mysql_unescape_byte(input[bs + 1]));
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            // #[gamma::skip(literal.int_to_zero, reason = "interrupted campaign: timeout or out of memory")]
            cursor = bs + 2;
            seg_start = cursor;
        }
        output.extend_bytes(&input[seg_start..field_end]);
        output.finish_field();
    }

    fn try_read_general_mysql_direct(&mut self, input: &[u8], output: &mut RecordStorage, header: bool) -> DirectReadOutcome {
        #[cfg(test)]
        if self.force_general_parser {
            return DirectReadOutcome::Fallback;
        }
        if self.failed
            || self.windowed
            || self.dialect.comment.is_some()
            || self.blank_records != BlankRecords::Preserve
            || !matches!(self.nulls, Nulls::None | Nulls::Mysql)
            || (self.syntax.quoting_enabled() && self.nulls != Nulls::Mysql)
            || self.field_count != FieldCount::Flexible
            || self.limits != Limits::DEFAULT
            || self.dialect.record_ending != RecordEnding::Newline
            || self.dialect.escape != Escape::Mysql
            || self.skip_initial_space
            || !self.dialect.delimiter_tail().is_empty()
            || self.trim != Whitespace::NONE
            || input.len() > max_offset()
        {
            return DirectReadOutcome::Fallback;
        }
        let record_start = self.location;
        if record_start >= input.len() {
            return DirectReadOutcome::Fallback;
        }
        let limit_end = input.len().min(record_start.saturating_add(DIRECT_READ_MAX_BYTES));
        let delim = self.dialect.delimiter;
        let quote = self.dialect.quote;
        let quoting = self.syntax.quoting_enabled();
        let null_aware = !header && self.nulls == Nulls::Mysql;

        output.clear_fields();
        let mut pos = record_start;
        let mut escaped_lfs = 0_u64;
        // #[gamma::skip(bool_expr.negate, reason = "this loop exits only through return; its never-valued result is never negated")]
        loop {
            let field_start = pos;
            let mut strippable_from = field_start;
            let mut first_escape: Option<usize> = None;
            loop {
                let Some(rel) = input
                    .get(pos..limit_end)
                    .and_then(|remaining| find3_near(delim, b'\n', b'\\', remaining))
                else {
                    output.clear_fields();
                    return DirectReadOutcome::Fallback;
                };
                let at = pos + rel;
                let b = input[at];
                if b == b'\\' {
                    if first_escape.is_none() {
                        first_escape = Some(at);
                    }
                    if input.get(at + 1) == Some(&b'\n') {
                        escaped_lfs += 1;
                    }
                    // #[gamma::skip(literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    pos = at + 2;
                    strippable_from = pos;
                    continue;
                }
                let is_eol = b == b'\n';
                // Only an unescaped CR after the latest escape pair can form
                // CRLF; a CR consumed as the escaped byte sits below
                // `strippable_from` and remains field content.
                let field_end = if is_eol && at > strippable_from && input[at - 1] == b'\r' {
                    at - 1
                } else {
                    at
                };
                if let Some(esc) = first_escape {
                    Self::append_mysql_escaped_field(output, input, field_start, field_end, esc, null_aware);
                } else {
                    output.append_field(&input[field_start..field_end]);
                }
                pos = at + 1;
                if is_eol {
                    if quoting && find1(quote, &input[record_start..pos]).is_some() {
                        output.clear_fields();
                        return DirectReadOutcome::Fallback;
                    }
                    self.finish_general_direct(input, output, record_start, pos, null_aware, 1 + escaped_lfs);
                    return DirectReadOutcome::Committed;
                }
                break;
            }
        }
    }

    fn read_physical_storage_general(&mut self, input: &[u8], output: &mut RecordStorage, header: bool) -> Result<bool, Error> {
        if self.try_read_general_direct(input, output, header) == DirectReadOutcome::Committed
            || self.try_read_general_mysql_direct(input, output, header) == DirectReadOutcome::Committed
        {
            return Ok(true);
        }
        let Some(record) = self.next_physical_record(input, header)? else {
            return Ok(false);
        };
        record.spans.copy_into_storage(output, record.byte_range().len());
        output.set_null_aware(record.null_aware);
        output.set_location(record.byte_range(), record.index());
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroUsize;

    use coseva_unsafe::span::Span;
    use coseva_unsafe::storage::RecordStorage;

    use super::{DirectReadOutcome, Engine, TEST_MAX_OFFSET, max_offset};
    use crate::ErrorKind;
    use crate::config::{BlankRecords, Dialect, Limits, Nulls, ParserSettings, RecordEnding, Whitespace};
    use crate::encoding::{DecodeField, DecodeRecord};
    use crate::engine::ResumeState;
    use crate::format::Dynamic;

    #[test]
    fn poisoned_fast_storage_reads_preserve_existing_fields() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.failed = true;
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        let error = engine
            .read_physical_storage::<Dynamic>(input, &mut output, false)
            .expect_err("poisoned byte reads must fail");
        assert_eq!(error.kind(), ErrorKind::ParserFailed);
        let error = engine
            .read_physical_text_storage::<Dynamic>(input, &mut output)
            .expect_err("poisoned text reads must fail");
        assert_eq!(error.kind(), ErrorKind::ParserFailed);
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
        assert_eq!(engine.location, 0);
    }

    /// Restores the real `Span::MAX_OFFSET` when a test's override goes out
    /// of scope, even on panic, so a shrunk bound never leaks into another
    /// test sharing this thread.
    struct MaxOffsetGuard;

    impl MaxOffsetGuard {
        fn shrink_to(bound: usize) -> Self {
            TEST_MAX_OFFSET.with(|cell| cell.set(Some(bound)));
            Self
        }
    }

    impl Drop for MaxOffsetGuard {
        fn drop(&mut self) {
            TEST_MAX_OFFSET.with(|cell| cell.set(None));
        }
    }

    /// This test proves `parse_positioned_record`'s bound check is
    /// load-bearing: `MaxOffsetGuard::shrink_to(8)` lowers `max_offset()` to
    /// 8 bytes while the 13-byte input window exceeds it, so the record must
    /// be rejected with `LocationOverflow` rather than build a span whose
    /// offset would collide with a flag bit. A real `Span::MAX_OFFSET + 1`
    /// input is exabytes on a 64-bit target (`NULL_FLAG` bytes) and
    /// unreachable in a unit test; shrinking the bound reaches the same
    /// branch cheaply.
    #[test]
    fn parse_positioned_record_rejects_a_window_past_the_offset_bound() {
        let _guard = MaxOffsetGuard::shrink_to(8);
        assert_eq!(max_offset(), 8);

        let input = b"aaaaaaaaaa,b\n"; // 13 bytes, past the shrunk bound
        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        let mut engine = Engine::from_config(input, settings);

        let error = engine
            .parse_positioned_record::<Dynamic>(input, false)
            .expect_err("a window past the offset bound must be rejected");
        assert_eq!(error.kind(), ErrorKind::LocationOverflow);
    }

    /// A window of exactly `max_offset()` bytes must parse: the largest
    /// representable offset is `MAX_OFFSET` itself, so the guard rejects only
    /// what genuinely overflows. Sitting the input exactly on the boundary is
    /// what makes this test sensitive to the comparison widening to `>=`; a
    /// window comfortably inside the bound would pass either way.
    #[test]
    fn parse_positioned_record_accepts_a_window_exactly_on_the_offset_bound() {
        let input = b"a,b\n";
        let _guard = MaxOffsetGuard::shrink_to(input.len());
        assert_eq!(max_offset(), input.len());

        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        let mut engine = Engine::from_config(input, settings);

        engine
            .parse_positioned_record::<Dynamic>(input, false)
            .expect("a window exactly on the offset bound must parse normally");
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[test]
    fn speculative_span_begin_obeys_the_exact_portable_offset_bound() {
        let input = b"a,b\n";
        for bound in [input.len() - 1, input.len(), input.len() + 1] {
            let _guard = MaxOffsetGuard::shrink_to(bound);
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
            assert_eq!(engine.try_begin_spans(input), input.len() <= bound);
            assert!(!engine.failed);
        }
    }

    #[test]
    fn direct_readers_accept_the_offset_boundary_but_decline_larger_windows() {
        let input = b"a|b\n";
        for bound in [input.len() - 1, input.len(), input.len() + 1] {
            let _guard = MaxOffsetGuard::shrink_to(bound);
            for mysql in [false, true] {
                let mut settings = ParserSettings::unheaded(
                    Dialect {
                        delimiter: b'|',
                        escape: if mysql { super::Escape::Mysql } else { super::Escape::DoubleQuote },
                        ..Dialect::CSV
                    },
                    Limits::DEFAULT,
                );
                if mysql {
                    settings.nulls = Nulls::Mysql;
                }
                let mut engine = Engine::from_config(input, settings);
                let mut output = RecordStorage::new();
                output.append_field(b"retained");
                let outcome = if mysql {
                    engine.try_read_general_mysql_direct(input, &mut output, false)
                } else {
                    engine.try_read_general_direct(input, &mut output, false)
                };
                let expected = if input.len() <= bound {
                    DirectReadOutcome::Committed
                } else {
                    DirectReadOutcome::Fallback
                };
                assert_eq!(outcome, expected);
                if outcome == DirectReadOutcome::Committed {
                    assert_eq!(output.iter().collect::<Vec<_>>(), [b"a", b"b"]);
                    assert_eq!(engine.location, input.len());
                    let at_eof = if mysql {
                        engine.try_read_general_mysql_direct(input, &mut output, false)
                    } else {
                        engine.try_read_general_direct(input, &mut output, false)
                    };
                    assert_eq!(at_eof, DirectReadOutcome::Fallback);
                    assert_eq!(output.iter().collect::<Vec<_>>(), [b"a", b"b"]);
                    assert_eq!((engine.location, engine.record_index), (input.len(), 1));
                } else {
                    assert_eq!(output.iter().collect::<Vec<_>>(), [b"retained"]);
                    assert_eq!(engine.location, 0);
                }
            }
        }
    }

    #[test]
    fn max_offset_fallback_is_the_exact_span_bound() {
        TEST_MAX_OFFSET.with(|cell| cell.set(None));
        assert_eq!(max_offset(), Span::MAX_OFFSET);
    }

    #[test]
    fn location_overflow_marks_the_engine_failed_for_later_reads() {
        let _guard = MaxOffsetGuard::shrink_to(3);
        let input = b"a,b\n";
        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        let mut engine = Engine::from_config(input, settings);

        let first = engine
            .fill_record_spans::<Dynamic>(input, false)
            .expect_err("the input exceeds the shrunk span bound");
        assert_eq!(first.kind(), ErrorKind::LocationOverflow);
        assert!(engine.failed);

        let second = engine
            .fill_record_spans::<Dynamic>(input, false)
            .expect_err("a failed parser must remain failed");
        assert_eq!(second.kind(), ErrorKind::ParserFailed);
    }

    #[cfg(any(test, feature = "index"))]
    #[test]
    fn plain_framing_propagates_a_span_bound_failure_without_advancing_the_record() {
        let input = b"a,b\n";
        let _guard = MaxOffsetGuard::shrink_to(input.len() - 1);
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.cursor_start = 0;
        let error = engine.frame_plain_record::<Dynamic>(input).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::LocationOverflow);
        assert_eq!(error.location().byte, 0);
        assert!(engine.failed);
        assert_eq!((engine.location, engine.record_index), (0, 0));
    }

    #[test]
    fn headers_window_propagates_location_overflow_and_marks_engine_failed() {
        let input = b"a,b\n1,2\n";
        let _guard = MaxOffsetGuard::shrink_to(3);
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        let error = engine.headers_window(input, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::LocationOverflow);
        assert!(engine.failed);
    }

    /// `start` is the lower bound of the search, and in this fixture the first
    /// candidate `\n` sits directly at `start == 0`. Under `RecordEnding::CrLf`,
    /// a bare `\n` with nothing preceding it in the window cannot be confirmed
    /// by a `\r`, so the `at > start` guard must reject it without reading
    /// `input[at - 1]` (which would underflow at index 0). Widening the guard
    /// to `>=`, or loosening the `&&` to `||`, lets that read happen and panics
    /// on the underflowed index.
    #[test]
    fn find_record_ending_rejects_a_bare_newline_at_the_window_start() {
        let dialect = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        let input = b"\n";
        let engine = Engine::from_config(input, settings);

        assert_eq!(engine.find_record_ending(input, 0), None);
    }

    #[cfg(any(test, feature = "multibyte"))]
    #[test]
    fn find_record_ending_advances_one_byte_after_a_rejected_lead() {
        let dialect = Dialect {
            record_ending: RecordEnding::Byte(b';'),
            ending_tail: crate::config::Tail::of(b";x"),
            ..Dialect::default()
        };
        let input = b";;x";
        let engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));

        assert_eq!(
            engine.find_record_ending(input, 0),
            Some(3),
            "the second adjacent lead is the start of the confirmed ending"
        );
    }

    #[test]
    fn ignored_record_skipping_sets_an_exact_fresh_resume_checkpoint() {
        let input = b"\na\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.blank_records = BlankRecords::Skip;
        engine.location = 0;
        engine.resume = ResumeState::new();

        engine.skip_ignored_records(input);

        assert_eq!(engine.location, 1);
        assert_eq!(engine.resume.record_start, 1);
        assert_eq!(engine.resume.scanned_to, 1);
        assert_eq!(engine.resume.field_start, 1);
        assert!(!engine.resume.in_quotes);
        assert!(!engine.resume.ignored);
    }

    #[test]
    fn fill_record_spans_honors_the_cached_skip_decision_exactly() {
        let input = b"\na\n";

        let mut do_not_skip = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        do_not_skip.blank_records = BlankRecords::Skip;
        do_not_skip.skips_records = false;
        let (range, _) = do_not_skip
            .fill_record_spans::<Dynamic>(input, false)
            .expect("valid blank record")
            .expect("record present");
        assert_eq!(range, 0..1);

        let mut do_skip = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        do_skip.blank_records = BlankRecords::Skip;
        do_skip.skips_records = true;
        let (range, _) = do_skip
            .fill_record_spans::<Dynamic>(input, false)
            .expect("valid data record")
            .expect("record present");
        assert_eq!(range, 1..3);
    }

    /// The header record is never null-aware, even when a NULL policy is
    /// configured: `with_null_aware` is gated on `!header`, so the header
    /// short-circuits to `false` before the policy is even asked about.
    #[test]
    fn next_physical_record_header_is_never_null_aware_under_a_null_policy() {
        let settings = ParserSettings {
            nulls: Nulls::Mysql,
            ..ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT)
        };
        let input = b"a,\n";
        let mut engine = Engine::from_config(input, settings);

        let record = engine
            .next_physical_record(input, true)
            .expect("valid record")
            .expect("a record is present");
        assert!(!record.is_null_aware());

        // Not null-aware means an empty field reads back as legacy `None`,
        // not as a present-but-empty value, even though the field itself
        // (an unescaped, non-`\N` empty string) is not an explicit NULL.
        let field = Option::<&[u8]>::decode_field_from_record(&record, 1, "field").expect("field decodes");
        assert_eq!(field, None);
    }

    /// A data record under a NULL policy (here `Nulls::Mysql`, whose sentinel
    /// is the literal `\N`, not emptiness) is null-aware, and that awareness
    /// is what lets a present-but-empty field be told apart from an absent
    /// one: `Option<&[u8]>` decodes it to `Some(&[])`, not `None`.
    #[test]
    fn next_physical_record_marks_data_records_null_aware_under_a_null_policy() {
        let settings = ParserSettings {
            nulls: Nulls::Mysql,
            ..ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT)
        };
        let input = b"a,\n";
        let mut engine = Engine::from_config(input, settings);

        let record = engine
            .next_physical_record(input, false)
            .expect("valid record")
            .expect("a record is present");
        assert!(record.is_null_aware());

        let field = Option::<&[u8]>::decode_field_from_record(&record, 1, "field").expect("field decodes");
        assert_eq!(field, Some(&b""[..]));
    }

    /// Without any NULL policy (`Nulls::None`), a data record stays
    /// legacy-not-null-aware: an empty field decodes to `None`, exactly as it
    /// would for ordinary CSV with no NULL concept at all.
    #[test]
    fn next_physical_record_leaves_data_records_not_null_aware_without_a_null_policy() {
        let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        assert_eq!(settings.nulls, Nulls::None);
        let input = b"a,\n";
        let mut engine = Engine::from_config(input, settings);

        let record = engine
            .next_physical_record(input, false)
            .expect("valid record")
            .expect("a record is present");
        assert!(!record.is_null_aware());

        let field = Option::<&[u8]>::decode_field_from_record(&record, 1, "field").expect("field decodes");
        assert_eq!(field, None);
    }

    #[test]
    fn owned_storage_skip_and_capacity_state_are_directly_observable() {
        let input = b"\na\n";
        let mut skipped = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        skipped.blank_records = BlankRecords::Skip;
        skipped.skips_records = true;
        let mut skipped_output = RecordStorage::new();
        assert!(
            skipped
                .read_physical_storage::<Dynamic>(input, &mut skipped_output, false)
                .expect("valid record")
        );
        assert_eq!(skipped_output.byte_range(), 1..3);
        assert_eq!(skipped_output.get(0), Some(&b"a"[..]));

        let mut preserved = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        preserved.blank_records = BlankRecords::Skip;
        preserved.skips_records = false;
        let mut preserved_output = RecordStorage::new();
        assert!(
            preserved
                .read_physical_storage::<Dynamic>(input, &mut preserved_output, false)
                .expect("valid blank record")
        );
        assert_eq!(preserved_output.byte_range(), 0..1);
        assert_eq!(preserved_output.get(0), Some(&b""[..]));

        let tiny = b"a\n";
        let mut hinted = Engine::from_config(tiny, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        hinted.owned_hint = (32, 128);
        let mut new_output = RecordStorage::new();
        assert!(
            hinted
                .read_physical_storage::<Dynamic>(tiny, &mut new_output, false)
                .expect("valid hinted record")
        );
        assert!(new_output.field_capacity() >= 32);
        assert!(new_output.byte_capacity() >= 128);
        assert_eq!(hinted.owned_hint, (1, 1));

        let mut reusable = Engine::from_config(tiny, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        reusable.owned_hint = (32, 128);
        let mut allocated = RecordStorage::with_capacity(1, 1);
        assert!(
            reusable
                .read_physical_storage::<Dynamic>(tiny, &mut allocated, false)
                .expect("valid reusable record")
        );
        assert!(allocated.field_capacity() < 32);
        assert!(allocated.byte_capacity() < 128);
        assert_eq!(reusable.owned_hint, (32, 128));

        let wide = b"aa,bb,cc,dd\n";
        let mut allocated_hint = Engine::from_config(wide, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        allocated_hint.owned_hint = (0, 0);
        let mut allocated_wide = RecordStorage::with_capacity(4, 8);
        assert!(
            allocated_hint
                .read_physical_storage::<Dynamic>(wide, &mut allocated_wide, false)
                .expect("valid allocated wide record")
        );
        assert_eq!(
            allocated_hint.owned_hint,
            (0, 0),
            "reusable storage must not teach the brand-new-record size hint"
        );

        let mut learning = Engine::from_config(wide, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        learning.owned_hint = (2, 3);
        let mut learning_output = RecordStorage::new();
        assert!(
            learning
                .read_physical_storage::<Dynamic>(wide, &mut learning_output, false)
                .expect("valid wide record")
        );
        assert_eq!(learning_output.len(), 4);
        assert_eq!(learning_output.bytes_len(), 8);
        assert_eq!(learning.owned_hint, (4, 8));
    }

    #[test]
    fn new_owned_records_do_not_keep_an_outlier_capacity_hint() {
        for mut input in [vec![b'x'; 32_768], b"x,".repeat(511)] {
            input.extend_from_slice(b"\na\nb\n");
            let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            for record in 0..3 {
                let mut output = RecordStorage::new();
                assert!(
                    engine
                        .read_physical_storage::<Dynamic>(&input, &mut output, false)
                        .expect("valid record")
                );
                if record == 2 {
                    assert_eq!(output.get(0), Some(b"b".as_slice()));
                    assert!(output.byte_capacity() < 1024);
                    assert!(output.field_capacity() < 32);
                }
            }
        }
    }

    #[test]
    fn new_owned_records_keep_a_small_variation_capacity_hint() {
        let input = b"abcdefgh\na\nabcdefgh\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        for _ in 0..3 {
            let mut output = RecordStorage::new();
            assert!(
                engine
                    .read_physical_storage::<Dynamic>(input, &mut output, false)
                    .expect("valid record")
            );
            assert_eq!(engine.owned_hint, (1, 8));
        }
    }

    #[test]
    fn general_storage_preserves_reservation_and_null_awareness() {
        let mut raw = Vec::from(&b"\""[..]);
        for _ in 0..100 {
            raw.extend_from_slice(b"\"\"");
        }
        raw.extend_from_slice(b"\"\r\n");
        let dialect = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let mut reserve_engine = Engine::from_config(&raw, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        let mut reserved = RecordStorage::new();
        assert!(
            reserve_engine
                .read_physical_storage::<Dynamic>(&raw, &mut reserved, false)
                .expect("valid escaped record")
        );
        assert_eq!(reserved.bytes_len(), 100);
        assert!(
            reserved.byte_capacity() >= raw.len(),
            "the general copy reserves the physical record width before decoding"
        );

        let input = b"a,\r\n";
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        let mut null_engine = Engine::from_config(input, settings);
        let mut null_output = RecordStorage::new();
        assert!(
            null_engine
                .read_physical_storage::<Dynamic>(input, &mut null_output, false)
                .expect("valid null-aware record")
        );
        assert!(null_output.null_aware());
        assert_eq!(null_output.is_null(0), Some(false));
        assert_eq!(null_output.is_null(1), Some(false));
    }

    #[test]
    fn trim_scope_remains_behaviorally_exact_when_the_fast_guard_is_absent() {
        let input = b"  header  \n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.trim = Whitespace::FIELDS;
        let record = engine
            .next_physical_record(input, true)
            .expect("valid header")
            .expect("header present");
        assert_eq!(record.get(0), Some(&b"  header  "[..]));
    }

    #[test]
    fn read_physical_storage_returns_false_at_eof() {
        let input = b"";
        let mut storage = RecordStorage::new();

        // non-general at EOF
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(engine.read_physical_storage::<Dynamic>(input, &mut storage, false), Ok(false));

        // general parsing at EOF
        let dialect = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let mut gen_engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        assert_eq!(gen_engine.read_physical_storage::<Dynamic>(input, &mut storage, false), Ok(false));
    }

    #[test]
    fn read_physical_storage_trims_and_presizes_fresh_storage() {
        let trimmed = b" a \n";
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.trim = Whitespace::FIELDS;
        let mut trimming = Engine::from_config(trimmed, settings);
        let mut output = RecordStorage::new();
        assert!(trimming.read_physical_storage::<Dynamic>(trimmed, &mut output, false).unwrap());
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"a"]);

        let mut unalloc_storage = RecordStorage::new();
        let mut norm_eng = Engine::from_config(b"a,b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(
            norm_eng.read_physical_storage::<Dynamic>(b"a,b\n", &mut unalloc_storage, false),
            Ok(true)
        );
        assert_eq!(unalloc_storage.iter().collect::<Vec<_>>(), [b"a", b"b"]);
    }

    #[test]
    fn read_physical_storage_reports_poisoned_and_general_parse_errors() {
        let mut storage = RecordStorage::new();

        let mut fail_eng = Engine::from_config(b"a,b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        fail_eng.failed = true;
        assert_eq!(
            fail_eng
                .read_physical_storage::<Dynamic>(b"a,b\n", &mut storage, false)
                .unwrap_err()
                .kind(),
            ErrorKind::ParserFailed
        );

        let crlf_dialect = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let mut gen_err_eng = Engine::from_config(b"\"bad unterminated\n", ParserSettings::unheaded(crlf_dialect, Limits::DEFAULT));
        assert_eq!(
            gen_err_eng
                .read_physical_storage::<Dynamic>(b"\"bad unterminated\n", &mut storage, false)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
    }

    #[test]
    fn record_ending_helpers_confirm_byte_crlf_and_newline_widths() {
        let byte_dialect = Dialect {
            record_ending: RecordEnding::Byte(b';'),
            ..Dialect::default()
        };
        let engine_byte = Engine::from_config(b"a,b;c,d;", ParserSettings::unheaded(byte_dialect, Limits::DEFAULT));
        assert_eq!(engine_byte.find_record_ending(b"a,b;c,d;", 0), Some(4));
        assert_eq!(engine_byte.record_ending_width_at(b";", 0), NonZeroUsize::new(1));
        assert_eq!(engine_byte.record_ending_width_at(b"x", 0), None);

        #[cfg(any(test, feature = "multibyte"))]
        {
            let mb_end_dialect = Dialect {
                record_ending: RecordEnding::Byte(b';'),
                ending_tail: crate::config::Tail::of(b";;"),
                ..Dialect::default()
            };
            let mb_eng = Engine::from_config(b";;;", ParserSettings::unheaded(mb_end_dialect, Limits::DEFAULT));
            assert_eq!(mb_eng.record_ending_width_at(b";;;", 0), NonZeroUsize::new(2));
            assert_eq!(mb_eng.record_ending_width_at(b";x", 0), None);
        }

        let crlf_dialect = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let engine_crlf = Engine::from_config(b"foo\r\n", ParserSettings::unheaded(crlf_dialect, Limits::DEFAULT));
        assert_eq!(engine_crlf.find_record_ending(b"foo\r\n", 0), Some(5));
        assert_eq!(engine_crlf.record_ending_width_at(b"\r\n", 0), NonZeroUsize::new(2));
        assert_eq!(engine_crlf.record_ending_width_at(b"\n", 0), None);

        let nl_dialect = Dialect {
            record_ending: RecordEnding::Newline,
            ..Dialect::default()
        };
        let engine_nl = Engine::from_config(b"foo\r\n", ParserSettings::unheaded(nl_dialect, Limits::DEFAULT));
        assert_eq!(engine_nl.record_ending_width_at(b"\r\n", 0), NonZeroUsize::new(2));
        assert_eq!(engine_nl.record_ending_width_at(b"\n", 0), NonZeroUsize::new(1));
    }

    #[test]
    fn fill_record_spans_skips_ignored_records_and_reports_poisoned_parser() {
        let skip_input = b"#comment\n\n a , b \n";
        let mut skip_settings = ParserSettings::unheaded(
            Dialect {
                comment: Some(b'#'),
                ..Dialect::default()
            },
            Limits::DEFAULT,
        );
        skip_settings.blank_records = BlankRecords::Skip;
        skip_settings.trim = Whitespace::ALL;
        let mut skip_eng = Engine::from_config(skip_input, skip_settings);
        let res = skip_eng.fill_record_spans::<Dynamic>(skip_input, false);
        assert!(res.unwrap().is_some());
        assert_eq!(skip_eng.fill_record_spans::<Dynamic>(skip_input, false).unwrap(), None);

        let mut fail_eng = Engine::from_config(b"a,b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        fail_eng.failed = true;
        assert_eq!(
            fail_eng.fill_record_spans::<Dynamic>(b"a,b\n", false).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );

        let mut no_skip_eng = Engine::from_config(b"\n\na,b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        no_skip_eng.skip_blank_lines(b"\n\na,b\n");
        assert_eq!(no_skip_eng.location, 0);
    }
}
