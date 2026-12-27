// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cursor and window movement, including rewind and staging.

#[cfg(not(any(test, feature = "std")))]
use alloc::boxed::Box;
#[cfg(target_arch = "x86_64")]
use core::marker::PhantomData;

#[cfg(target_arch = "x86_64")]
use coseva_unsafe::record;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use coseva_unsafe::record::BorrowedQuotedOutcome;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use coseva_unsafe::record::PlainDecline;
#[cfg(target_arch = "x86_64")]
use coseva_unsafe::search;
#[cfg(target_arch = "x86_64")]
use coseva_unsafe::storage::{CheckedRefill, RecordStorage};

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use super::borrowed_parser;
#[cfg(target_arch = "x86_64")]
use super::owned_parser;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use super::record_parser::{try_parse_default_borrowed_plain_cached, try_parse_default_borrowed_quoted_window};
#[cfg(target_arch = "x86_64")]
use super::record_parser::{try_parse_default_plain_packed_ascii_cached, try_parse_default_plain_packed_cached};
use super::{
    Advance, ChunkCursorState, CursorState, Engine, FILTER_BACKOFF, NO_OFFSET, ResumeState, earliest, not_positioned, truncated_by_window,
};
use crate::byte_record::ByteRecord;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::config::Nulls;
use crate::config::{BlankRecords, Escape, FieldCount, RecordEnding, Syntax, Tail};
use crate::error::{Error, ErrorKind};
use crate::filter::{ColumnKind, Predicate};
use crate::format::{CsvFormat, Dynamic};
use crate::record::Record;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::search::find2;
use crate::search::{Literal, count1, find1, find1_near, find2_near, find3_near};
use crate::text_record::TextRecord;
#[cfg(test)]
mod remediation_tests;
#[cfg(test)]
mod survivor_tests;

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[derive(Clone, Copy, Eq, PartialEq)]
enum WindowFastOutcome {
    Record,
    NeedMore,
    Fallback,
}

#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
enum OwnedFastParseMode {
    Plain,
    QuoteAware { lines: u64, interior_quoted: bool },
}

/// Deferred cursor-advance token returned by the owned-record fast parsers.
///
/// [`TextRecord::try_refill_checked_with`] rolls back only record storage if
/// UTF-8 validation fails, so `parse_positioned_owned_fast` and
/// `parse_window_owned_fast` leave `Engine` cursor state untouched and hand
/// back this token. Callers commit the cursor advance only after
/// `try_refill_checked_with` returns `Some(commit)`.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
pub(super) struct OwnedFastCommit {
    record_start: usize,
    end: usize,
    index: u64,
    mode: OwnedFastParseMode,
}

#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent dialect switch copied out of the engine for the window scan, not a state that an enum could name"
)]
struct WindowScanConfig {
    quoting: bool,
    delimiter: u8,
    delimiter_tail: Tail,
    quote: u8,
    terminator: u8,
    ending_tail: Tail,
    crlf: bool,
    escape: Escape,
    permits_unquoted_quotes: bool,
    permits_any_backslash: bool,
    permits_trailing_ws: bool,
    skip_initial_space: bool,
    max_record: usize,
    max_field: usize,
}

/// Transactional refill adapter for positioned owned-text parsing.
///
/// Leaves `Engine` cursor state uncommitted until the caller applies the
/// returned [`OwnedFastCommit`] after UTF-8 validation succeeds.
#[cfg(target_arch = "x86_64")]
pub(super) struct PositionedOwnedFastTextRefill<F>(pub(super) PhantomData<F>);

#[cfg(target_arch = "x86_64")]
impl<F: CsvFormat> CheckedRefill<(&mut Engine, &[u8]), OwnedFastCommit> for PositionedOwnedFastTextRefill<F> {
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into the slice owned fast path"
    )]
    fn refill(self, (engine, input): (&mut Engine, &[u8]), storage: &mut RecordStorage) -> Option<OwnedFastCommit> {
        engine.parse_positioned_owned_fast::<F>(input, storage)
    }
}

/// Transactional refill adapter for windowed owned-text parsing.
///
/// Leaves `Engine` cursor state uncommitted until the caller applies the
/// returned [`OwnedFastCommit`] after UTF-8 validation succeeds.
#[cfg(target_arch = "x86_64")]
struct WindowOwnedFastTextRefill<F>(PhantomData<F>);

#[cfg(target_arch = "x86_64")]
impl<F: CsvFormat> CheckedRefill<(&mut Engine, &[u8]), OwnedFastCommit> for WindowOwnedFastTextRefill<F> {
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into the streaming owned fast path"
    )]
    fn refill(self, (engine, input): (&mut Engine, &[u8]), storage: &mut RecordStorage) -> Option<OwnedFastCommit> {
        engine.parse_window_owned_fast::<F>(input, storage)
    }
}

impl Engine {
    #[inline]
    fn prepare_advance(&mut self, input: &[u8]) -> Result<(), Error> {
        self.ensure_headers(input)
    }

    /// Try the steady-state fast path for [`Self::advance`].
    ///
    /// Positions on the next record when headers are already settled, nothing
    /// is skipped, and the previous record was already consumed.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates per-record advance call overhead on SliceReader"
    )]
    pub(crate) fn try_advance_fast(&mut self, input: &[u8]) -> bool {
        if !self.failed && self.headers_initialized && self.location != self.cursor_start && self.location < input.len() {
            if self.skips_records {
                let first = input[self.location];
                if {
                    // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "a live ignored checkpoint starts within its supported current window; creation, widening and compaction preserve record_start <= input.len(), so the right operand already rejects every ignored checkpoint")]
                    self.resume.ignored || self.resume.record_start <= input.len()
                } || (self.blank_records == BlankRecords::Skip
                    && (first == b'\n' || first == b'\r' || first == self.record_terminator()))
                    || self.dialect.comment == Some(first)
                {
                    // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                    return false;
                }
            }
            self.cursor_start = self.location;
            self.cursor_index = self.record_index;
            self.cursor_end = NO_OFFSET;
            return true;
        }
        false
    }

    /// Check for a clean EOF on the fast path.
    ///
    /// Used only after [`Self::try_advance_fast`] returns `false`, avoiding
    /// `next_line_slow` on the final iteration of a slice.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "keeps clean EOF inline on the cold exit of next_line_fast")]
    pub(crate) fn try_eof_fast(&mut self, input: &[u8]) -> bool {
        if !self.failed && self.headers_initialized && self.location == input.len() && self.location != self.cursor_start {
            self.cursor_start = NO_OFFSET;
            return true;
        }
        false
    }

    #[cold]
    #[inline(never)]
    fn advance_slow<F: CsvFormat>(&mut self, input: &[u8]) -> Result<bool, Error> {
        self.prepare_advance(input)?;
        self.settle::<F>(input)?;
        Ok(self.position(input))
    }

    /// Move to the next record without parsing it.
    ///
    /// Returns `false` after EOF. Views parse lazily, so syntax errors are
    /// reported when a view materializes the record.
    ///
    /// # Errors
    ///
    /// Returns a parse error from header discovery or a prior parser failure.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keeps steady-state SliceReader advance inline while outlining cold setup/EOF"
    )]
    pub(crate) fn advance<F: CsvFormat>(&mut self, input: &[u8]) -> Result<bool, Error> {
        #[expect(
            unused_braces,
            clippy::blocks_in_conditions,
            reason = "the condition block isolates the equivalent fast-to-slow dispatch mutation from both callee guards and the return body"
        )]
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "a successful fast call only positions an already-settled non-EOF record; the slow path makes the same cursor writes without parsing, errors, allocation or counter changes, and failed fast calls have no effects")]
        { self.try_advance_fast(input) } {
            return Ok(true);
        }
        #[expect(
            unused_braces,
            clippy::blocks_in_conditions,
            reason = "the block isolates the equivalent clean-EOF shortcut mutation from the other advance conditions"
        )]
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "successful clean EOF has settled headers and no untouched record; the slow path only sets the same unpositioned cursor, with no parsing, errors, allocation, checkpoint or counter changes; false EOF calls have no effects")]
        { self.try_eof_fast(input) } {
            return Ok(false);
        }
        self.advance_slow::<F>(input)
    }

    /// Move to the next record satisfying `predicate`, skipping the rest.
    ///
    /// Matching compares parsed field bytes after CSV quoting and escaping,
    /// without UTF-8 decoding. When the dialect and predicate permit it,
    /// non-matches may be skipped by scanning raw input for a literal; candidates
    /// are still fully parsed before acceptance, so results match filtering
    /// [`Self::advance`]. Missing headers match no records, a header name more
    /// than one column carries is an error, and the accepted record is already
    /// parsed.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    pub(crate) fn advance_with_filter<F: CsvFormat>(&mut self, input: &[u8], predicate: &Predicate) -> Result<bool, Error> {
        self.prepare_advance(input)?;
        self.settle::<F>(input)?;
        self.cursor_start = NO_OFFSET;

        let column = match predicate.column().kind() {
            ColumnKind::Index(index) => *index,
            ColumnKind::Name(name) => match self.named_filter_column(input, name.as_bytes())? {
                Some(column) => column,
                None => return Ok(false),
            },
        };

        let literal = self.skip_literal_for::<F>(predicate);
        match literal {
            Some(literal) => self.advance_with_literal_filter_loop::<F>(input, predicate, column, literal),
            None => self.advance_with_scanning_filter_loop::<F>(input, predicate, column),
        }
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the literal-present specialization must eliminate unavailable skip-record work from the candidate loop"
    )]
    fn advance_with_literal_filter_loop<F: CsvFormat>(
        &mut self,
        input: &[u8],
        predicate: &Predicate,
        column: usize,
        literal: &Literal,
    ) -> Result<bool, Error> {
        // The offset of a located candidate we have not yet parsed past.
        let mut pending: Option<usize> = None;
        loop {
            if self.skip_toward_literal(input, literal, &mut pending) == input.len() {
                return Ok(false);
            }
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if self.filter_candidate_matches::<F>(input, predicate, column)? {
                return Ok(true);
            }
        }
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the no-literal filter loop is hot and this preserves the prior monomorphized candidate body"
    )]
    fn advance_with_scanning_filter_loop<F: CsvFormat>(
        &mut self,
        input: &[u8],
        predicate: &Predicate,
        column: usize,
    ) -> Result<bool, Error> {
        loop {
            self.skip_ignored_records(input);
            if self.location == input.len() {
                return Ok(false);
            }
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if self.filter_candidate_matches::<F>(input, predicate, column)? {
                return Ok(true);
            }
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    fn can_filter_plain_candidate<F: CsvFormat>(&self, input: &[u8]) -> bool {
        !self.failed
            && self.owned_parser.is_some()
            && self.is_csv_format::<F>()
            && self.borrowed_quotes == 0
            && {
                // #[gamma::skip(relational.lt_to_le, tag = "equivalent", reason = "equality leaves zero bytes, which cannot satisfy the positive borrowed-probe length; subtraction at equality is safe and changes no state or resources")]
                self.location < input.len()
            }
            && input.len() - self.location >= borrowed_parser::DEFAULT_BORROWED_PROBE
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "both filter loops call this once per candidate and rely on it folding into their hot path"
    )]
    // #[gamma::skip(fn_value.ok, reason = "interrupted campaign: timeout or out of memory")]
    fn filter_candidate_matches<F: CsvFormat>(&mut self, input: &[u8], predicate: &Predicate, column: usize) -> Result<bool, Error> {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        ))]
        if self.can_filter_plain_candidate::<F>(input) && self.try_begin_spans(input) {
            let record_start = self.location;
            if let Ok(consumed) =
                try_parse_default_borrowed_plain_cached::<b','>(input, record_start, &mut self.spans, &mut self.plain_mask_cache)
            {
                let end = record_start + consumed;
                let index = self.record_index;
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                self.location = end;
                self.record_index = index + 1;
                if self.windowed {
                    if end == input.len() {
                        self.note_terminated();
                    }
                    self.fold_plain_record_terminator(record_start, true, b'\n');
                }
                let field = self.spans.resolved(input).get(column);
                if !predicate.matches_field(field) {
                    return Ok(false);
                }
                self.cursor_start = record_start;
                self.cursor_index = index;
                self.cursor_end = end;
                self.staged_valid = false;
                return Ok(true);
            }
        }
        // Failure was checked before the loop and any parse error returns
        // immediately, so the general fill helper's per-candidate poison
        // check would be redundant here.
        let (range, index) = self.parse_positioned_record::<F>(input, false)?;
        let field = self.spans.resolved(input).get(column);
        if !predicate.matches_field(field) {
            return Ok(false);
        }

        // Use the parsed record start: skipped comments and blank records may
        // have moved past the earlier offset.
        self.cursor_start = range.start;
        self.cursor_index = index;
        self.cursor_end = range.end;
        self.staged_valid ^= self.staged_valid;
        Ok(true)
    }

    /// Skip ahead toward the next occurrence of `literal`, the same shortcut
    /// [`Self::advance_with_filter`] takes inline.
    ///
    /// Exposed separately for the push front end, which interleaves the skip
    /// with its own per-chunk absorb/borrow bookkeeping rather than owning
    /// the whole filter loop the way the pull front ends do. Only ever moves
    /// `self.location` past a record ending [`Self::seek_candidate`] has
    /// already proven complete, so it is safe to call between any two calls
    /// to [`Self::advance`] regardless of whether more input may still
    /// arrive — except before headers are known, when a call this early would
    /// have nothing to tell the still-unconsumed header record apart from a
    /// rejected data one, and could skip straight over it. The pull front
    /// ends never reach that state because they call `ensure_headers` before
    /// this shortcut runs at all, so the caller checks it instead.
    ///
    /// `pending` is the caller's own loop-local memo of the last located
    /// candidate, reset once per outer filter call exactly as the local of
    /// the same name in [`Self::advance_with_filter`] is; `filter_backoff`
    /// persists on the engine across calls so repeated scans that skip
    /// nothing still back off.
    pub(crate) fn skip_toward_literal(&mut self, input: &[u8], literal: &Literal, pending: &mut Option<usize>) -> usize {
        if !self.headers_initialized {
            return self.location;
        }
        match *pending {
            Some(hit) if self.location <= hit => {}
            _ if self.filter_backoff > 0 => self.filter_backoff -= 1,
            _ => {
                let (hit, skipped) = self.seek_candidate(input, literal);
                self.filter_backoff = if skipped { 0 } else { FILTER_BACKOFF };
                *pending = Some(hit);
            }
        }
        self.location
    }

    /// Borrow one field of the current record without building a [`Record`].
    ///
    /// The io and push filter loops test a single column, so they need the
    /// span table but not the [`Record`] wrapper built over it. Resolving the
    /// one span directly is what this saves; the spans themselves still have
    /// to be materialized, since the field's extent is not known before that.
    ///
    /// # Panics
    ///
    /// Panics if [`Self::advance`] has not reported a record.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    #[inline]
    pub(crate) fn field<'a, F: CsvFormat>(&'a mut self, input: &'a [u8], column: usize) -> Result<Option<&'a [u8]>, Error> {
        self.materialize_full::<F>(input)?;
        Ok(self.spans.get(input, column))
    }

    /// Consume a record that was advanced to but never viewed.
    ///
    /// Skipping only needs the record extent, not full materialization.
    #[inline]
    pub(crate) fn settle<F: CsvFormat>(&mut self, input: &[u8]) -> Result<(), Error> {
        // Re-parse only when the cursor still points at an untouched record.
        if self.location == self.cursor_start {
            self.record_index = self.cursor_index;
            _ = self.parse_positioned_record::<F>(input, false)?;
        }
        Ok(())
    }

    /// Place the cursor on the next record, reporting whether one exists.
    pub(crate) fn position(&mut self, input: &[u8]) -> bool {
        if self.skips_records {
            self.skip_ignored_records(input);
        }
        if self.location == input.len() {
            self.cursor_start = NO_OFFSET;
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        }
        self.cursor_start = self.location;
        self.cursor_index = self.record_index;
        // `staged_valid` is only read with `cursor_end != NO_OFFSET`, so
        // leaving it stale avoids an extra hot-path store.
        self.cursor_end = NO_OFFSET;
        true
    }

    /// Rewind to the start of the current record if a view already advanced.
    pub(super) fn rewind_to_current(&mut self) {
        if self.cursor_start == NO_OFFSET {
            not_positioned();
        }
        // Untouched records are already at the right offset.
        if self.location != self.cursor_start {
            self.location = self.cursor_start;
            self.record_index = self.cursor_index;
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    fn commit_window_cursor(&mut self, record_start: usize, end: usize) {
        let index = self.record_index;
        self.cursor_start = record_start;
        self.cursor_index = index;
        self.cursor_end = end;
        self.staged_valid = false;
        self.location = end;
        self.record_index = index + 1;
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    fn defer_window_record(&mut self, input: &[u8], record_start: usize) -> WindowFastOutcome {
        #[cfg(not(test))]
        let _ = input;
        #[cfg(test)]
        self.note_window_parse(input, record_start);
        self.seed_resume(record_start);
        WindowFastOutcome::NeedMore
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    fn try_advance_window_short_plain<F: CsvFormat, const DELIMITER: u8>(
        &mut self,
        input: &[u8],
        record_start: usize,
    ) -> Option<WindowFastOutcome> {
        match find2(b'\n', b'"', &input[record_start..]) {
            None => Some(self.defer_window_record(input, record_start)),
            Some(rel) if input[record_start + rel] == b'\n' => {
                #[cfg(test)]
                self.note_window_parse(input, record_start);
                let line_end = record_start + rel;
                let content_end = if rel > 0 && input[line_end - 1] == b'\r' {
                    line_end - 1
                } else {
                    line_end
                };
                let mut pos = record_start;
                while let Some(d) = find1(
                    DELIMITER,
                    &input[
                        // #[gamma::skip(range.exclusive_to_inclusive, tag = "equivalent", reason = "the additional byte is the in-bounds LF or preceding CR, neither of which is a supported kernel delimiter; spans, state, errors and allocation work are unchanged")]
                        pos..content_end
                    ],
                ) {
                    _ = self.spans.try_push_input_bounded(pos..pos + d, false, usize::MAX, usize::MAX);
                    // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, literal.int_decrement, stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                    pos += d + 1;
                }
                _ = self.spans.try_push_input_bounded(pos..content_end, false, usize::MAX, usize::MAX);
                let end = line_end + 1;
                self.commit_window_cursor(record_start, end);
                if end == input.len() {
                    self.note_terminated();
                }
                self.fold_plain_record_terminator(record_start, true, b'\n');
                // Dispatch admits only None or PostgreSQL NULLs, never MySQL.
                let nulls = self.fmt_nulls::<F>();
                #[expect(
                    unused_braces,
                    clippy::blocks_in_conditions,
                    reason = "the condition block keeps the exact None-policy equivalence skip off the record commit body"
                )]
                if
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "the added Nulls::None case calls an empty match arm with no reads, span or cache changes, errors, counters, or allocations")]
                { !matches!(nulls, Nulls::None) } {
                    self.mark_null_spans_cold(input, nulls);
                }
                Some(WindowFastOutcome::Record)
            }
            Some(_) => None,
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates cursor-state spills and speculative framing on steady-state windowed records"
    )]
    fn try_advance_window_batched_delim<F: CsvFormat, const DELIMITER: u8>(&mut self, input: &[u8]) -> WindowFastOutcome {
        let record_start = self.location;
        if record_start >= input.len() || !self.try_begin_spans(input) {
            return WindowFastOutcome::Fallback;
        }
        let tail_len = input.len() - record_start;
        let plain_declined_on_quote = if self.borrowed_quotes == 0 {
            if tail_len < 32 {
                if let Some(outcome) = self.try_advance_window_short_plain::<F, DELIMITER>(input, record_start) {
                    return outcome;
                }
                true
            } else {
                match try_parse_default_borrowed_plain_cached::<DELIMITER>(input, record_start, &mut self.spans, &mut self.plain_mask_cache)
                {
                    Ok(consumed) => {
                        #[cfg(test)]
                        self.note_window_parse(input, record_start);
                        let end = record_start + consumed;
                        self.commit_window_cursor(record_start, end);
                        if end == input.len() {
                            self.note_terminated();
                        }
                        self.fold_plain_record_terminator(record_start, true, b'\n');
                        let nulls = self.fmt_nulls::<F>();
                        #[expect(
                            unused_braces,
                            clippy::blocks_in_conditions,
                            reason = "the condition block isolates the exact None-policy equivalence"
                        )]
                        if
                        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "the added Nulls::None case calls an empty match arm without reads, state changes, errors, counters or allocations")]
                        { !matches!(nulls, Nulls::None) } {
                            self.mark_null_spans_cold(input, nulls);
                        }
                        return WindowFastOutcome::Record;
                    }
                    Err(reason) => reason == PlainDecline::Quote,
                }
            }
        } else {
            true
        };

        if plain_declined_on_quote && self.dialect.escape == Escape::DoubleQuote {
            #[cfg(test)]
            {
                self.streaming_work.quoted_probes += 1;
            }
            match try_parse_default_borrowed_quoted_window::<DELIMITER>(input, record_start, &mut self.spans, self.windowed) {
                BorrowedQuotedOutcome::Parsed { consumed, quoted, lines } => {
                    #[cfg(test)]
                    self.note_window_parse(input, record_start);
                    let end = record_start + consumed;
                    self.commit_window_cursor(record_start, end);
                    self.note_terminated();
                    if self.windowed {
                        self.fold_record_lines(record_start, lines);
                    } else if !quoted {
                        self.fold_plain_record_terminator(record_start, true, b'\n');
                    }
                    if quoted {
                        self.borrowed_quotes = borrowed_parser::BORROWED_QUOTE_RUN;
                    } else {
                        self.borrowed_quotes = self.borrowed_quotes.saturating_sub(1);
                    }
                    let nulls = self.fmt_nulls::<F>();
                    #[expect(
                        unused_braces,
                        clippy::blocks_in_conditions,
                        reason = "the condition block isolates this exact equivalent mutation from the record commit body"
                    )]
                    if
                    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "the added Nulls::None case calls an empty match arm without reads, state changes, errors, or allocations")]
                    { !matches!(nulls, Nulls::None) } {
                        self.mark_null_spans_cold(input, nulls);
                    }
                    return WindowFastOutcome::Record;
                }
                // Only the x86 carry-less multiply kernel reports NeedMore.
                #[cfg(target_arch = "x86_64")]
                BorrowedQuotedOutcome::NeedMore => {
                    return self.defer_window_record(input, record_start);
                }
                #[cfg(not(target_arch = "x86_64"))]
                BorrowedQuotedOutcome::NeedMore | BorrowedQuotedOutcome::Declined => {}
                #[cfg(target_arch = "x86_64")]
                BorrowedQuotedOutcome::Declined => {}
            }
        }
        WindowFastOutcome::Fallback
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into the streaming fast path"
    )]
    fn try_advance_window_fast<F: CsvFormat>(&mut self, input: &[u8]) -> WindowFastOutcome {
        if self.failed
            || !self.headers_initialized
            || (self.owned_parser.is_none() && !self.borrowed_fast_nulls)
            || !self.fmt_plain_kernel::<F>()
            || self.location == self.cursor_start
            || self.should_scan_resume(self.location)
        {
            return WindowFastOutcome::Fallback;
        }
        if self.staged_form_owned {
            #[cfg(target_arch = "x86_64")]
            {
                return self.try_stage_window_owned_fast::<F>(input);
            }
            #[cfg(not(target_arch = "x86_64"))]
            return WindowFastOutcome::Fallback;
        }
        #[expect(
            unused_braces,
            clippy::blocks_in_conditions,
            reason = "the block isolates the equivalent CSV dispatch shortcut from the callee and fallback body"
        )]
        if
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "supported CSV format options also select comma in plain_delimiter; fallback invokes the identical batched comma parser exactly once, with unchanged reads, errors, state, ordering and allocation effects")]
        { self.is_csv_format::<F>() } {
            return self.try_advance_window_batched_delim::<F, b','>(input);
        }
        match self.plain_delimiter::<F>() {
            Some(b',') => self.try_advance_window_batched_delim::<F, b','>(input),
            Some(b'\t') => self.try_advance_window_batched_delim::<F, b'\t'>(input),
            Some(b';') => self.try_advance_window_batched_delim::<F, b';'>(input),
            Some(b'|') => self.try_advance_window_batched_delim::<F, b'|'>(input),
            _ => WindowFastOutcome::Fallback,
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn try_stage_window_owned_fast<F: CsvFormat>(&mut self, input: &[u8]) -> WindowFastOutcome {
        if self.owned_parser.is_none() || !self.batched_plain_unchecked || self.location >= input.len() {
            return WindowFastOutcome::Fallback;
        }
        if input.len() - self.location < 64 && search::find2(b'\n', b'"', &input[self.location..]).is_none() {
            #[cfg(test)]
            self.note_window_parse(input, self.location);
            self.seed_resume(self.location);
            return WindowFastOutcome::NeedMore;
        }
        let Some(mut staged) = self.staged_record.take() else {
            return WindowFastOutcome::Fallback;
        };
        if staged.storage().is_unallocated() {
            self.staged_record = Some(staged);
            return WindowFastOutcome::Fallback;
        }
        let record_start = self.location;
        let index = self.record_index;
        let parsed = self.try_read_window_owned_fast::<F>(input, staged.storage_mut());
        self.staged_record = Some(staged);
        if parsed {
            self.cursor_start = record_start;
            self.cursor_index = index;
            self.cursor_end = self.location;
            self.staged_valid = true;
            return WindowFastOutcome::Record;
        }
        WindowFastOutcome::Fallback
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn try_parse_owned_quoted_fast_delim<const DELIMITER: u8, const CERTIFY_ASCII: bool, const COUNT_LINES: bool>(
        &self,
        input: &[u8],
        record_start: usize,
        index: u64,
        storage: &mut RecordStorage,
    ) -> Option<OwnedFastCommit> {
        let token = self.owned_quoted_clmul?;
        let (consumed, quote_flags, lines) = record::try_parse_default_owned_quoted_with_token::<DELIMITER, CERTIFY_ASCII, COUNT_LINES>(
            token,
            input,
            record_start,
            storage,
        )?;
        let end = record_start + consumed;
        storage.set_location(record_start..end, index);
        Some(OwnedFastCommit {
            record_start,
            end,
            index,
            mode: OwnedFastParseMode::QuoteAware {
                lines,
                interior_quoted: quote_flags.is_interior(),
            },
        })
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the delimiter and avoids cursor-state spills on steady-state windowed owned reads"
    )]
    fn parse_window_owned_fast_delim<const DELIMITER: u8>(&mut self, input: &[u8], storage: &mut RecordStorage) -> Option<OwnedFastCommit> {
        let record_start = self.location;
        let index = self.record_index;
        storage.clear_fields();
        if self.interior_quotes == 0 && input[record_start] != b'"' {
            let consumed =
                try_parse_default_plain_packed_ascii_cached::<DELIMITER>(input, record_start, storage, &mut self.plain_mask_cache);
            if let Some(consumed) = consumed {
                let end = record_start + consumed;
                storage.set_location(record_start..end, index);
                return Some(OwnedFastCommit {
                    record_start,
                    end,
                    index,
                    mode: OwnedFastParseMode::Plain,
                });
            }
        }
        self.try_parse_owned_quoted_fast_delim::<DELIMITER, true, true>(input, record_start, index, storage)
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "inlining folds the delimiter on steady-state slice owned reads")]
    fn parse_positioned_owned_fast_delim<const DELIMITER: u8>(
        &mut self,
        input: &[u8],
        storage: &mut RecordStorage,
    ) -> Option<OwnedFastCommit> {
        let record_start = self.cursor_start;
        let index = self.cursor_index;
        storage.clear_fields();
        if self.interior_quotes == 0 && input[record_start] != b'"' {
            let consumed =
                try_parse_default_plain_packed_ascii_cached::<DELIMITER>(input, record_start, storage, &mut self.plain_mask_cache);
            if let Some(consumed) = consumed {
                let end = record_start + consumed;
                storage.set_location(record_start..end, index);
                return Some(OwnedFastCommit {
                    record_start,
                    end,
                    index,
                    mode: OwnedFastParseMode::Plain,
                });
            }
        }
        if self.windowed {
            self.try_parse_owned_quoted_fast_delim::<DELIMITER, true, true>(input, record_start, index, storage)
        } else {
            self.try_parse_owned_quoted_fast_delim::<DELIMITER, true, false>(input, record_start, index, storage)
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "keeps cursor commit inline after fast owned parse")]
    fn commit_positioned_owned_fast_mode<const WINDOWED: bool>(&mut self, input: &[u8], commit: OwnedFastCommit) {
        self.location = commit.end;
        self.record_index = commit.index + 1;
        match commit.mode {
            OwnedFastParseMode::QuoteAware { lines, interior_quoted } => {
                if WINDOWED {
                    self.note_terminated();
                    self.fold_record_lines(commit.record_start, lines);
                }
                if interior_quoted {
                    self.interior_quotes = owned_parser::INTERIOR_QUOTE_RUN;
                } else {
                    self.interior_quotes = self.interior_quotes.saturating_sub(1);
                }
            }
            OwnedFastParseMode::Plain => {
                if WINDOWED {
                    if commit.end == input.len() {
                        self.note_terminated();
                    }
                    self.fold_plain_record_terminator(commit.record_start, true, b'\n');
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "keeps cursor commit inline after fast owned parse")]
    pub(super) fn commit_positioned_owned_fast(&mut self, input: &[u8], commit: OwnedFastCommit) {
        if self.windowed {
            self.commit_positioned_owned_fast_mode::<true>(input, commit);
        } else {
            self.commit_positioned_owned_fast_mode::<false>(input, commit);
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "keeps cursor commit inline after fast windowed owned parse")]
    fn commit_window_owned_fast(&mut self, input: &[u8], commit: OwnedFastCommit) {
        #[cfg(test)]
        self.note_window_parse(input, commit.record_start);
        self.location = commit.end;
        self.record_index = commit.index + 1;
        self.release_positioned_record();
        match commit.mode {
            OwnedFastParseMode::QuoteAware { lines, interior_quoted } => {
                self.note_terminated();
                self.fold_record_lines(commit.record_start, lines);
                if interior_quoted {
                    self.interior_quotes = owned_parser::INTERIOR_QUOTE_RUN;
                } else {
                    self.interior_quotes = self.interior_quotes.saturating_sub(1);
                }
            }
            OwnedFastParseMode::Plain => {
                if commit.end == input.len() {
                    self.note_terminated();
                }
                self.fold_plain_record_terminator(commit.record_start, true, b'\n');
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the delimiter and commits in-place on steady-state windowed ByteRecord reads"
    )]
    fn try_read_window_owned_fast_delim<const DELIMITER: u8>(&mut self, input: &[u8], storage: &mut RecordStorage) -> bool {
        let record_start = self.location;
        let index = self.record_index;
        storage.clear_fields();
        if self.interior_quotes == 0
            && input[record_start] != b'"'
            && let Some(consumed) =
                try_parse_default_plain_packed_cached::<DELIMITER>(input, record_start, storage, &mut self.plain_mask_cache)
        {
            #[cfg(test)]
            self.note_window_parse(input, record_start);
            let end = record_start + consumed;
            storage.set_location(record_start..end, index);
            self.location = end;
            self.record_index = index + 1;
            self.release_positioned_record();
            if end == input.len() {
                self.note_terminated();
            }
            self.fold_plain_record_terminator(record_start, true, b'\n');
            return true;
        }
        if let Some(commit) = self.try_parse_owned_quoted_fast_delim::<DELIMITER, false, true>(input, record_start, index, storage) {
            self.commit_window_owned_fast(input, commit);
            return true;
        }
        false
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the delimiter and commits in-place on steady-state positioned ByteRecord reads"
    )]
    fn try_read_positioned_owned_fast_delim<const DELIMITER: u8>(&mut self, input: &[u8], storage: &mut RecordStorage) -> bool {
        let record_start = self.cursor_start;
        let index = self.cursor_index;
        storage.clear_fields();
        if self.interior_quotes == 0
            && input[record_start] != b'"'
            && let Some(consumed) =
                try_parse_default_plain_packed_cached::<DELIMITER>(input, record_start, storage, &mut self.plain_mask_cache)
        {
            let end = record_start + consumed;
            storage.set_location(record_start..end, index);
            self.location = end;
            self.record_index = index + 1;
            if self.windowed {
                if end == input.len() {
                    self.note_terminated();
                }
                self.fold_plain_record_terminator(record_start, true, b'\n');
            }
            return true;
        }
        if self.windowed {
            if let Some(commit) = self.try_parse_owned_quoted_fast_delim::<DELIMITER, false, true>(input, record_start, index, storage) {
                self.commit_positioned_owned_fast_mode::<true>(input, commit);
                return true;
            }
        } else if let Some(commit) = self.try_parse_owned_quoted_fast_delim::<DELIMITER, false, false>(input, record_start, index, storage)
        {
            self.commit_positioned_owned_fast_mode::<false>(input, commit);
            return true;
        }
        false
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into positioned ByteRecord reads"
    )]
    pub(super) fn try_read_positioned_owned_fast<F: CsvFormat>(&mut self, input: &[u8], storage: &mut RecordStorage) -> bool {
        if self.is_csv_format::<F>() {
            return self.try_read_positioned_owned_fast_delim::<b','>(input, storage);
        }
        match self.plain_delimiter::<F>() {
            Some(b',') => self.try_read_positioned_owned_fast_delim::<b','>(input, storage),
            Some(b'\t') => self.try_read_positioned_owned_fast_delim::<b'\t'>(input, storage),
            Some(b';') => self.try_read_positioned_owned_fast_delim::<b';'>(input, storage),
            Some(b'|') => self.try_read_positioned_owned_fast_delim::<b'|'>(input, storage),
            _ => false,
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into windowed ByteRecord reads"
    )]
    fn try_read_window_owned_fast<F: CsvFormat>(&mut self, input: &[u8], storage: &mut RecordStorage) -> bool {
        if self.is_csv_format::<F>() {
            return self.try_read_window_owned_fast_delim::<b','>(input, storage);
        }
        match self.plain_delimiter::<F>() {
            Some(b',') => self.try_read_window_owned_fast_delim::<b','>(input, storage),
            Some(b'\t') => self.try_read_window_owned_fast_delim::<b'\t'>(input, storage),
            Some(b';') => self.try_read_window_owned_fast_delim::<b';'>(input, storage),
            Some(b'|') => self.try_read_window_owned_fast_delim::<b'|'>(input, storage),
            _ => false,
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "keeps slice owned fast-path check inline without call overhead")]
    pub(super) fn can_read_positioned_owned_fast<F: CsvFormat>(&self, storage: &RecordStorage) -> bool {
        !self.failed
            && self.cursor_start != NO_OFFSET
            && self.cursor_end == NO_OFFSET
            && self.positioned_owned_fast
            && self.fmt_plain_kernel::<F>()
            && !storage.is_unallocated()
    }

    #[cfg(target_arch = "x86_64")]
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into the slice owned fast path"
    )]
    pub(super) fn parse_positioned_owned_fast<F: CsvFormat>(
        &mut self,
        input: &[u8],
        storage: &mut RecordStorage,
    ) -> Option<OwnedFastCommit> {
        if self.is_csv_format::<F>() {
            return self.parse_positioned_owned_fast_delim::<b','>(input, storage);
        }
        match self.plain_delimiter::<F>() {
            Some(b',') => self.parse_positioned_owned_fast_delim::<b','>(input, storage),
            Some(b'\t') => self.parse_positioned_owned_fast_delim::<b'\t'>(input, storage),
            Some(b';') => self.parse_positioned_owned_fast_delim::<b';'>(input, storage),
            Some(b'|') => self.parse_positioned_owned_fast_delim::<b'|'>(input, storage),
            _ => None,
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into the streaming owned fast path"
    )]
    fn can_read_window_owned_fast<F: CsvFormat>(&self, input: &[u8], storage: &RecordStorage) -> bool {
        !self.failed
            && self.headers_initialized
            && self.owned_parser.is_some()
            && self.batched_plain_unchecked
            && self.fmt_plain_kernel::<F>()
            && self.location != self.cursor_start
            && !self.should_scan_resume(self.location)
            && !storage.is_unallocated()
            && self.location < input.len()
    }

    /// Returns whether a short (`< 64` byte) non-EOF default-CSV tail is
    /// guaranteed to need more input before a complete record or syntax error
    /// can occur, avoiding speculative scalar parse-and-rewind cycles.
    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn short_window_needs_more<F: CsvFormat, const TEXT: bool>(&mut self, input: &[u8]) -> bool {
        if !self.failed
            && self.headers_initialized
            && self.owned_parser.is_some()
            && self.batched_plain_unchecked
            && self.fmt_plain_kernel::<F>()
            && self.location != self.cursor_start
            && !self.should_scan_resume(self.location)
            && input.len().saturating_sub(self.location) < 64
            && search::find2(b'\n', b'"', &input[self.location..]).is_none()
            && (!TEXT || input[self.location..].is_ascii())
        {
            self.seed_resume(self.location);
            return true;
        }
        false
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into the streaming owned fast path"
    )]
    fn parse_window_owned_fast<F: CsvFormat>(&mut self, input: &[u8], storage: &mut RecordStorage) -> Option<OwnedFastCommit> {
        if self.is_csv_format::<F>() {
            return self.parse_window_owned_fast_delim::<b','>(input, storage);
        }
        match self.plain_delimiter::<F>() {
            Some(b',') => self.parse_window_owned_fast_delim::<b','>(input, storage),
            Some(b'\t') => self.parse_window_owned_fast_delim::<b'\t'>(input, storage),
            Some(b';') => self.parse_window_owned_fast_delim::<b';'>(input, storage),
            Some(b'|') => self.parse_window_owned_fast_delim::<b'|'>(input, storage),
            _ => None,
        }
    }

    /// Position on the next record of a window that may not end the stream.
    ///
    /// A record settles once it ends before the window edge or consumes a
    /// confirmed terminator at the edge; an edge record without a confirmed
    /// terminator rewinds the cursor and returns [`Advance::NeedMore`].
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "measured: the body is over the inlining threshold, and leaving it out of line costs the chunk parser 29 instructions per record in call frame alone"
    )]
    pub(crate) fn advance_window<F: CsvFormat>(&mut self, input: &[u8], at_eof: bool) -> Result<Advance, Error> {
        if at_eof {
            return self
                .advance::<F>(input)
                .map(|found| if found { Advance::Record } else { Advance::Done });
        }

        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        ))]
        match self.try_advance_window_fast::<F>(input) {
            WindowFastOutcome::Record => return Ok(Advance::Record),
            WindowFastOutcome::NeedMore => return Ok(Advance::NeedMore),
            WindowFastOutcome::Fallback => {}
        }

        if !self.window_headers_ready(input)? {
            return Ok(Advance::NeedMore);
        }
        let saved = self.chunk_cursor_state();
        match self.speculate(|engine| engine.try_advance_window::<F>(input)) {
            Ok(Some(end)) if self.window_settled(input, end) => Ok(Advance::Record),
            Ok(_) => {
                self.rewind_chunk(saved);
                Ok(Advance::NeedMore)
            }
            Err(error) => self.rewind_chunk_or_fail(saved, error, input.len()),
        }
    }

    #[cold]
    #[inline(never)]
    fn rewind_chunk(&mut self, saved: ChunkCursorState) {
        self.restore_chunk_cursor(saved);
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining avoids a per-record call frame on every streaming window advance"
    )]
    fn speculate<T>(&mut self, parse: impl FnOnce(&mut Self) -> T) -> T {
        // The enclosing window operation discards the incomplete-input marker
        // for an open quote or split separator and retries normally at EOF.
        self.speculative_window = true;
        let result = parse(self);
        self.speculative_window = false;
        result
    }

    fn error_truncated_by_window(&self, error: &Error, len: usize) -> bool {
        match error.kind() {
            ErrorKind::InvalidUtf8(_) | ErrorKind::UnexpectedQuote => false,
            ErrorKind::FieldCountMismatch { .. } if self.terminated => false,
            _ => truncated_by_window(error, len, self.separator_lookahead()),
        }
    }

    #[cold]
    #[inline(never)]
    fn rewind_chunk_or_fail(&mut self, saved: ChunkCursorState, error: Error, len: usize) -> Result<Advance, Error> {
        if self.error_truncated_by_window(&error, len) {
            self.restore_chunk_cursor(saved);
            return Ok(Advance::NeedMore);
        }
        Err(error)
    }

    /// Return the widest separator lookahead required by this dialect.
    ///
    /// Returns one byte when neither the delimiter nor the record ending has a
    /// tail.
    pub(crate) fn separator_lookahead(&self) -> usize {
        let delimiter = self.dialect.delimiter_tail().as_slice().len();
        let ending = self.dialect.ending_tail().as_slice().len();
        1 + delimiter.max(ending)
    }

    #[cold]
    #[inline(never)]
    fn rewind_to(&mut self, saved: CursorState) {
        self.restore_cursor(saved);
    }

    #[cold]
    #[inline(never)]
    fn rewind_or_fail(&mut self, saved: CursorState, error: Error, len: usize) -> Result<Advance, Error> {
        if self.error_truncated_by_window(&error, len) {
            self.restore_cursor(saved);
            return Ok(Advance::NeedMore);
        }
        Err(error)
    }

    /// Position on and parse the next record, reporting where it ends.
    #[expect(
        clippy::inline_always,
        reason = "three window callers share this body; leaving it out of line costs a call per record"
    )]
    #[inline(always)]
    pub(super) fn try_advance_window<F: CsvFormat>(&mut self, input: &[u8]) -> Result<Option<usize>, Error> {
        if self.failed {
            return Err(self.error(input, ErrorKind::ParserFailed, self.location));
        }
        if !self.headers_initialized && !self.ensure_headers_window(input)? {
            return Ok(None);
        }
        self.settle::<F>(input)?;
        if !self.position(input) {
            return Ok(None);
        }
        let record_start = self.location;
        // Fast resume: when a live checkpoint already proves this window holds
        // no whole record, skip re-parsing the settled prefix and ask for more
        // input directly. A checkpoint only exists for a record a narrower
        // window already refused, so the common case of a record that fits the
        // window it first appears in never reaches the scan.
        if
        // #[gamma::skip(cond.always_false, reason = "interrupted campaign: timeout or out of memory")]
        self.should_scan_resume(record_start) && self.window_lacks_record::<F>(input) {
            return Ok(None);
        }
        #[cfg(test)]
        self.note_window_parse(input, record_start);
        let outcome = if self.staged_form_owned && self.can_stage_owned() {
            self.stage_owned::<F>(input)
        } else {
            self.materialize_full::<F>(input).map(|(range, _)| range.end)
        };
        // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
        self.checkpoint_after_parse(input, record_start, &outcome);
        outcome.map(Some)
    }

    /// Record, or keep, a resume checkpoint whenever a full parse turned out to
    /// leave the record incomplete, so the next wider window resumes instead of
    /// re-parsing the prefix.
    ///
    /// This only seeds the checkpoint when there is not already one for this
    /// record: a checkpoint the scan itself advanced must survive the rewind
    /// that follows, or resuming would restart from the record's beginning
    /// every time and stay quadratic.
    #[inline]
    fn checkpoint_after_parse(&mut self, input: &[u8], record_start: usize, outcome: &Result<usize, Error>) {
        let incomplete = match outcome {
            Ok(end) => !self.window_settled(input, *end),
            Err(error) => truncated_by_window(error, input.len(), self.separator_lookahead()),
        };
        if incomplete {
            self.seed_resume(record_start);
        }
    }

    /// Seed a fresh resume checkpoint for `record_start` unless an eligible one
    /// is already in place.
    #[inline]
    fn seed_resume(&mut self, record_start: usize) {
        if self.resume.record_start == record_start {
            // #[gamma::skip(literal.bool_flip, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.resume.retry_scan = true;
        } else {
            self.resume = ResumeState::fresh(record_start);
        }
    }

    #[inline]
    fn should_scan_resume(&self, record_start: usize) -> bool {
        // Most straddling records fit after one refill. Only scan ahead after
        // a second incomplete parse, to bound work for longer records.
        self.resume.record_start == record_start && self.resume.retry_scan
    }

    #[cfg(test)]
    fn note_window_parse(&mut self, input: &[u8], record_start: usize) {
        self.streaming_work.parse_attempts += 1;
        self.streaming_work.parse_bytes += input.len().saturating_sub(record_start);
    }

    /// Whether a window may parse records straight into owned form.
    ///
    /// General parsing and `Compatible` are excluded for correctness. Comment
    /// and trim dialects are excluded on measurement: field-by-field owned
    /// copies cost more than copying the whole record once from spans.
    const fn can_stage_owned(&self) -> bool {
        !self.general_parsing
            && matches!(self.syntax, Syntax::Strict)
            && self.dialect.comment.is_none()
            && !self.trim.applies_to_scope(false)
    }

    /// Whether the current window provably holds no whole record starting at
    /// the checkpointed offset, resuming the boundary scan from where a
    /// narrower window left off.
    ///
    /// Returns `true` only when the answer is certain, in which case the caller
    /// may skip the full parse and ask for more input; `false` means "not
    /// proven", so the full parse still runs and stays authoritative for record
    /// contents, limits, errors, and recovery. Deferring is always sound, so
    /// every boundary that could complete a record or raise a definite error
    /// returns `false`; only a field or quote the window genuinely truncates
    /// pauses. The scan advances [`Self::resume`] so each byte is examined once
    /// across the growing windows, keeping the total work linear in the record
    /// length.
    ///
    /// The caller guarantees `self.resume.record_start == self.location` and
    /// that `self.location < input.len()`.
    #[inline]
    fn window_lacks_record<F: CsvFormat>(&mut self, input: &[u8]) -> bool {
        // #[gamma::skip(logical.and_remove_right, reason = "interrupted campaign: timeout or out of memory")]
        let simple_escape = self.fmt_quoting_enabled::<F>() && matches!(self.fmt_escape::<F>(), Escape::DoubleQuote);
        // #[gamma::skip(logical.and_remove_left, reason = "interrupted campaign: timeout or out of memory")]
        let simple_ending = simple_escape && !matches!(self.fmt_record_ending::<F>(), RecordEnding::CrLf);
        // #[gamma::skip(logical.and_remove_left, reason = "interrupted campaign: timeout or out of memory")]
        let simple_quotes = simple_ending && !self.fmt_permits_unquoted_quotes::<F>();
        // #[gamma::skip(logical.and_remove_left, reason = "interrupted campaign: timeout or out of memory")]
        let simple_whitespace = simple_quotes && !self.fmt_permits_trailing_whitespace::<F>();
        // #[gamma::skip(logical.and_remove_left, reason = "interrupted campaign: timeout or out of memory")]
        let simple_fields = simple_whitespace && !self.fmt_skip_initial_space::<F>();
        // #[gamma::skip(logical.and_remove_left, reason = "interrupted campaign: timeout or out of memory")]
        let simple_delimiter = simple_fields && self.dialect.delimiter_tail().is_empty();
        let simple_double_quote = simple_delimiter && self.dialect.ending_tail().is_empty();
        if simple_double_quote {
            let record_start = self.resume.record_start;
            let limit = self.limits.max_record_bytes.min(self.limits.max_field_bytes);
            if input.len() - record_start <= limit {
                return self.window_lacks_record_simple(
                    input,
                    self.fmt_delimiter::<F>(),
                    self.fmt_quote::<F>(),
                    self.fmt_terminator::<F>(),
                );
            }
            // `window_lacks_record_simple` skips unquoted delimiters, so recover
            // the last field start before handing off to the limit-aware scanner.
            if {
                // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "valid checkpoints have field_start <= scanned_to; equality only adds an empty recovery search with no reads or state changes")]
                !self.resume.in_quotes && {
                    // #[gamma::skip(relational.gt_to_ge, tag = "equivalent", reason = "equality adds only an empty recovery search that returns None without reads, allocations, or state changes")]
                    self.resume.scanned_to > self.resume.field_start
                }
            } && self.resume.scanned_to - record_start <= limit
            {
                let delimiter = self.fmt_delimiter::<F>();
                if let Some(rel) = input[self.resume.field_start..self.resume.scanned_to].iter().rposition(|&b| {
                    #[cfg(test)]
                    {
                        // Recovery revisits prefix bytes, unlike the resumed suffix.
                        self.streaming_work.resume_bytes += 1;
                    }
                    b == delimiter
                }) {
                    self.resume.field_start += rel + 1;
                }
            }
        }
        let config = self.window_scan_config::<F>();
        self.window_lacks_record_runtime(input, config)
    }

    fn window_scan_config<F: CsvFormat>(&self) -> WindowScanConfig {
        WindowScanConfig {
            quoting: self.fmt_quoting_enabled::<F>(),
            delimiter: self.fmt_delimiter::<F>(),
            delimiter_tail: self.dialect.delimiter_tail(),
            quote: self.fmt_quote::<F>(),
            terminator: self.fmt_terminator::<F>(),
            ending_tail: self.dialect.ending_tail(),
            crlf: matches!(self.fmt_record_ending::<F>(), RecordEnding::CrLf),
            escape: self.fmt_escape::<F>(),
            permits_unquoted_quotes: self.fmt_permits_unquoted_quotes::<F>(),
            permits_any_backslash: self.fmt_permits_any_backslash_escape::<F>(),
            permits_trailing_ws: self.fmt_permits_trailing_whitespace::<F>(),
            skip_initial_space: self.fmt_skip_initial_space::<F>(),
            max_record: self.limits.max_record_bytes,
            max_field: self.limits.max_field_bytes,
        }
    }

    /// Fast window-completeness scan for single-byte `DoubleQuote` dialects
    /// when the entire buffered record prefix fits within both `max_record_bytes`
    /// and `max_field_bytes`.
    ///
    /// Because no field or record limit can fire inside `record_start..input.len()`,
    /// unquoted scanning skips all delimiters and searches only for quotes and
    /// record terminators, confirming a field-opening quote by inspecting the
    /// single preceding byte.
    #[inline]
    fn window_lacks_record_simple(&mut self, input: &[u8], delimiter: u8, quote: u8, terminator: u8) -> bool {
        #[cfg(test)]
        {
            self.streaming_work.resume_bytes += input.len().saturating_sub(self.resume.scanned_to);
        }
        debug_assert!(!self.resume.ignored, "the window scan resumes a data record, never an ignored one");
        let record_start = self.resume.record_start;
        let len = input.len();
        let mut cursor = self.resume.scanned_to;
        let mut field_start = self.resume.field_start;
        let mut in_quotes = self.resume.in_quotes;

        // #[gamma::skip(bool_expr.negate, reason = "this loop exits only through return; its never-valued result is never negated")]
        loop {
            if
            // #[gamma::skip(cond.always_false, cond.negate, reason = "interrupted campaign: timeout or out of memory")]
            in_quotes {
                let Some(rel) = find1_near(quote, &input[cursor..len]) else {
                    self.resume = ResumeState {
                        record_start,
                        scanned_to: len,
                        field_start,
                        in_quotes:
                        // #[gamma::skip(literal.bool_flip, reason = "interrupted campaign: timeout or out of memory")]
                        true,
                        ignored: false,
                        retry_scan:
                        // #[gamma::skip(literal.bool_flip, reason = "interrupted campaign: timeout or out of memory")]
                        true,
                    };
                    // #[gamma::skip(literal.bool_flip, return_value.default, reason = "interrupted campaign: timeout or out of memory")]
                    return true;
                };
                let at = cursor + rel;
                if at + 1 >= len {
                    self.resume = ResumeState {
                        record_start,
                        scanned_to: at,
                        field_start,
                        in_quotes:
                        // #[gamma::skip(literal.bool_flip, reason = "interrupted campaign: timeout or out of memory")]
                        true,
                        ignored: false,
                        retry_scan:
                        // #[gamma::skip(literal.bool_flip, reason = "interrupted campaign: timeout or out of memory")]
                        true,
                    };
                    return true;
                }
                let next = input[
                // #[gamma::skip(arith.add_to_sub, reason = "interrupted campaign: timeout or out of memory")]
                at + 1];
                if
                // #[gamma::skip(cond.always_false, reason = "interrupted campaign: timeout or out of memory")]
                next == quote {
                    // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                    // #[gamma::skip(literal.int_decrement, literal.int_to_zero, reason = "interrupted campaign: timeout or out of memory")]
                    cursor = at + 2;
                    // #[gamma::skip(loop.delete_continue, reason = "interrupted campaign: timeout or out of memory")]
                    continue;
                }
                if next == delimiter {
                    field_start = at + 2;
                    cursor = at + {
                        // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "starting one byte earlier adds only the confirmed delimiter, distinct from the searched quote and terminator; field_start, scan results, checkpoints, counters and allocations are unchanged")]
                        2
                    };
                    in_quotes = false;
                    continue;
                }
                // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                return false;
            }

            let Some(rel) = find2_near(quote, terminator, &input[cursor..len]) else {
                self.resume = ResumeState {
                    record_start,
                    scanned_to: len,
                    field_start,
                    in_quotes: false,
                    ignored: false,
                    retry_scan: true,
                };
                return true;
            };
            let at = cursor + rel;
            if input[at] == quote {
                if at == record_start || input[at - 1] == delimiter {
                    in_quotes = true;
                    field_start = at;
                    cursor = at + 1;
                    continue;
                }
                // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                return false;
            }
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one contiguous state machine mirrors the parser's framing rules exactly"
    )]
    fn window_lacks_record_runtime(&mut self, input: &[u8], config: WindowScanConfig) -> bool {
        #[cfg(test)]
        {
            self.streaming_work.resume_bytes += input.len().saturating_sub(self.resume.scanned_to);
        }
        debug_assert!(!self.resume.ignored, "the window scan resumes a data record, never an ignored one");
        let record_start = self.resume.record_start;
        let quoting = config.quoting;
        let delimiter = config.delimiter;
        let delimiter_tail = config.delimiter_tail;
        let quote = config.quote;
        let terminator = config.terminator;
        let ending_tail = config.ending_tail;
        let crlf = config.crlf;
        let escape = config.escape;
        let unquoted_escape = escape.unquoted_byte();
        let permits_unquoted_quotes = config.permits_unquoted_quotes;
        let permits_any_backslash = config.permits_any_backslash;
        let permits_trailing_ws = config.permits_trailing_ws;
        let skip_initial_space = config.skip_initial_space;
        let max_record = config.max_record;
        let max_field = config.max_field;

        // How a quoted field escapes a quote: `DoubleQuote` writes it twice,
        // the others prefix an escape byte the in-quotes scan also stops on.
        let doubled = matches!(escape, Escape::DoubleQuote);
        let backslash = matches!(escape, Escape::Backslash(_));
        let quoted_escape = match escape {
            Escape::DoubleQuote => quote,
            Escape::Backslash(byte) | Escape::Unquoted(byte) => byte,
            Escape::Mysql => b'\\',
        };

        let mut cursor = self.resume.scanned_to;
        let mut field_start = self.resume.field_start;
        let mut in_quotes = self.resume.in_quotes;
        #[cfg(test)]
        let mut previous_cursor = None;

        // #[gamma::skip(bool_expr.negate, reason = "this loop exits only through return; its never-valued result is never negated")]
        loop {
            #[cfg(test)]
            {
                assert!(
                    previous_cursor.is_none_or(|previous| cursor > previous),
                    "a boundary scan must advance before scanning again"
                );
                previous_cursor = Some(cursor);
            }
            // Mirror the full parser's scan bound so a record or field that
            // has already overrun its limit falls through to the parse, which
            // is the one place a limit error is reported.
            let bound = record_start
                .saturating_add(max_record)
                .min(field_start.saturating_add(max_field))
                .saturating_add(1);
            let scan_end = bound.min(input.len());
            let limited = scan_end < input.len();

            if in_quotes {
                let slice = &input[cursor..scan_end];
                #[expect(
                    unused_braces,
                    clippy::blocks_in_conditions,
                    reason = "the condition block isolates this exact equivalent mutation from both search branches"
                )]
                let found = if
                // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "DoubleQuote makes quoted_escape equal quote; both allocation-free bounded searches return the same earliest byte and leave all scanner state and counters unchanged")]
                { doubled } {
                    find1_near(quote, slice)
                } else {
                    find2_near(quote, quoted_escape, slice)
                };
                let Some(rel) = found else {
                    // No closing quote or escape in reach: either the limit
                    // will bite (defer to the parser) or the field genuinely
                    // needs more input.
                    return self.pause_scan(record_start, scan_end, field_start, true, limited);
                };
                let at = cursor + rel;
                if !doubled && input[at] == quoted_escape {
                    if at + 1 >= scan_end {
                        // The escaped byte is not in the window yet.
                        return self.pause_scan(record_start, at, field_start, true, limited);
                    }
                    if backslash {
                        let escaped = input[at + 1];
                        if escaped != quote && escaped != quoted_escape && !permits_any_backslash {
                            // A backslash escaping neither a quote nor itself is
                            // an error the full parse reports.
                            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                            return false;
                        }
                    }
                    // gamma::skip(stmt.delete_assign, reason = "without cursor progress the loop repeatedly finds the same escape pair")
                    // #[gamma::skip(literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = at + 2;
                    continue;
                }
                if at + 1 >= scan_end {
                    // The byte after the quote decides close versus doubled,
                    // and it is not in the window yet.
                    return self.pause_scan(record_start, at, field_start, true, limited);
                }
                if doubled && input[at + 1] == quote {
                    // gamma::skip(stmt.delete_assign, reason = "without cursor progress the loop repeatedly finds the same doubled quote")
                    // #[gamma::skip(literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = at + 2;
                    continue;
                }
                // A closing quote: resolve what, if anything, follows it.
                let mut after = at + 1;
                if permits_trailing_ws {
                    while after < scan_end && matches!(input[after], b' ' | b'\t') {
                        if input[after] == delimiter
                            && (scan_end - (after + 1) < delimiter_tail.as_slice().len()
                                || delimiter_tail.confirms(&input[after + 1..scan_end]))
                        {
                            break;
                        }
                        // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        after += 1;
                    }
                    if after >= scan_end {
                        // Trailing whitespace runs to the window edge; let the
                        // full parse settle what follows once it arrives.
                        // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                        return false;
                    }
                }
                if input[after] == delimiter {
                    let tail_start = after + 1;
                    if scan_end - tail_start < delimiter_tail.as_slice().len() {
                        return self.pause_scan(record_start, at, field_start, true, limited);
                    }
                    if !delimiter_tail.confirms(&input[tail_start..scan_end]) {
                        // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                        return false;
                    }
                    let next = after + delimiter_tail.width();
                    field_start = next;
                    cursor = next;
                    in_quotes ^= in_quotes;
                    continue;
                }
                // A record ending or a stray byte after the quote: the full
                // parse owns both the boundary and any error.
                // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                return false;
            }

            let slice = &input[cursor..scan_end];
            let mut found = if quoting {
                find3_near(delimiter, quote, terminator, slice)
            } else {
                find2_near(delimiter, terminator, slice)
            };
            if crlf {
                // A `CrLf` dialect must judge every `\r`, so the scan stops on
                // it and hands the decision to the full parse.
                found = earliest(found, find1(b'\r', slice));
            }
            if let Some(escape_byte) = unquoted_escape {
                found = earliest(found, find1(escape_byte, slice));
            }
            let Some(rel) = found else {
                return self.pause_scan(record_start, scan_end, field_start, false, limited);
            };
            let at = cursor + rel;
            let byte = input[at];
            if unquoted_escape == Some(byte) {
                // An unquoted-field escape hides the next byte's meaning.
                if at + 1 >= scan_end {
                    return self.pause_scan(record_start, at, field_start, false, limited);
                }
                // #[gamma::skip(literal.int_to_zero, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                cursor = at + 2;
                continue;
            }
            if byte == delimiter {
                let tail_start = at + 1;
                if scan_end - tail_start < delimiter_tail.as_slice().len() {
                    return self.pause_scan(record_start, at, field_start, false, limited);
                }
                if !delimiter_tail.confirms(&input[tail_start..scan_end]) {
                    // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = tail_start;
                    continue;
                }
                let next = at + delimiter_tail.width();
                field_start = next;
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                cursor = next;
                continue;
            }
            #[expect(
                clippy::blocks_in_conditions,
                reason = "the condition block keeps the equivalence skip off nested real quote-handling mutations"
            )]
            if {
                // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "with quoting disabled the search cannot find quote: validated dialects keep delimiter, terminator, escape, and strict-CRLF CR distinct from quote")]
                quoting && byte == quote
            } {
                if at == field_start
                    || (skip_initial_space && field_start != record_start && input[field_start..at].iter().all(|&b| b == b' '))
                {
                    // Opens a quoted field, possibly past skipped leading
                    // spaces. The bound tracks the quote just as the strict
                    // scan did before it generalized.
                    in_quotes = true;
                    field_start = at;
                    cursor = at + 1;
                    continue;
                }
                if permits_unquoted_quotes {
                    // A stray quote is literal content in `Compatible` mode.
                    // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = at + 1;
                    continue;
                }
                // A quote away from a field start is an error the full parse
                // reports.
                // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
                return false;
            }
            // A multi-byte terminator lead can be ordinary field data. Confirm
            // its tail before handing a real boundary to the full parser.
            #[expect(
                clippy::blocks_in_conditions,
                reason = "the condition block keeps the equivalence skip off real tail-confirmation and cursor mutations"
            )]
            if {
                // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "an empty tail needs no bytes and always confirms, so the added branch performs no pause, cursor update, allocation, or different return")]
                byte == terminator && !ending_tail.is_empty()
            } {
                let tail_start = at + 1;
                if scan_end - tail_start < ending_tail.as_slice().len() {
                    return self.pause_scan(record_start, at, field_start, false, limited);
                }
                if !ending_tail.confirms(&input[tail_start..scan_end]) {
                    // #[gamma::skip(arith.add_to_mul, literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = at + 1;
                    continue;
                }
            }
            // A terminator, or a `\r` a `CrLf` dialect must judge: a record
            // boundary or an error, both for the full parse to resolve.
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        }
    }

    /// Save the boundary scan's progress and report whether the window still
    /// lacks a whole record.
    ///
    /// When a limit has already been crossed the scan stops proving anything
    /// and hands off to the full parse, which owns limit reporting.
    fn pause_scan(&mut self, record_start: usize, scanned_to: usize, field_start: usize, in_quotes: bool, limited: bool) -> bool {
        if limited {
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        }
        self.resume = ResumeState {
            record_start,
            scanned_to,
            field_start,
            in_quotes,
            ignored: false,
            // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            retry_scan: true,
        };
        true
    }

    /// Parse the positioned record straight into [`Self::staged_record`].
    ///
    /// `cursor_end` is published normally; `staged_valid` marks that spans
    /// were not built, so borrowed views re-parse through
    /// [`Self::materialize_full`].
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "incremental owned readers stage every settled record; folding the state handoff into the window advance removes a per-record call frame"
    )]
    fn stage_owned<F: CsvFormat>(&mut self, input: &[u8]) -> Result<usize, Error> {
        self.invalidate_staged_record();
        self.clear_terminated();

        // `position` just cleared `cursor_end`, so the owned kernel applies
        // directly.
        let mut staged = self.staged_record.take().unwrap_or_else(|| Box::new(ByteRecord::new()));
        let result = self.read_owned::<F>(input, &mut staged);
        self.staged_record = Some(staged);
        result?;

        self.note_owned_record_end::<F>(input);

        self.cursor_end = self.location;
        self.staged_valid = true;
        Ok(self.location)
    }

    /// Capture the header record from a window that may not end the stream.
    ///
    /// Returns whether the headers were resolved; `false` asks for more input.
    fn ensure_headers_window(&mut self, input: &[u8]) -> Result<bool, Error> {
        if !self.consume_first_record {
            self.headers_initialized = true;
            return Ok(true);
        }
        self.clear_terminated();
        let Some((range, index)) = self.fill_record_spans::<Dynamic>(input, true)? else {
            // No record yet; an empty window says nothing about the headers.
            return Ok(false);
        };
        if !self.window_settled(input, range.end) {
            return Ok(false);
        }
        self.header_record = Some(ByteRecord::copied_from(&Record::new(self.spans.resolved(input), range, index)));
        self.on_headers_changed();
        self.headers_initialized = true;
        Ok(true)
    }

    /// Everything the cursor must forget to retry a record on a wider window.
    fn cursor_state(&self) -> CursorState {
        CursorState {
            location: self.location,
            folded_upto: self.folded_upto,
            folded_lines: self.folded_lines,
            record_index: self.record_index,
            expected_fields: self.expected_fields,
            headers_initialized: self.headers_initialized,
            cursor_start: self.cursor_start,
            cursor_end: self.cursor_end,
            cursor_index: self.cursor_index,
            failed: self.failed,
        }
    }

    /// Everything a chunked retry on a wider window must forget.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "measured: taken on every chunked record, and spilling it costs 19 instructions each"
    )]
    fn chunk_cursor_state(&self) -> ChunkCursorState {
        ChunkCursorState {
            location: self.location,
            record_index: self.record_index,
            folded_lines: self.folded_lines,
            expected_fields: self.expected_fields,
            headers_initialized: self.headers_initialized,
        }
    }

    /// Put the cursor back where [`Self::chunk_cursor_state`] found it.
    fn restore_chunk_cursor(&mut self, saved: ChunkCursorState) {
        self.record_index = saved.record_index;
        // The fold tracks parsed records, so a speculative parse that is
        // rewound must give back the lines it counted along with the bytes.
        // Folding only advances from the record start, so anything past the
        // restored location belongs to the record being undone.
        self.folded_upto = self.folded_upto.min(saved.location);
        self.folded_lines = saved.folded_lines;
        self.location = saved.location;
        // A truncated speculative parse must not latch the first record width.
        self.expected_fields = saved.expected_fields;
        self.headers_initialized = saved.headers_initialized;
        // Rewinding may put the headers back out of reach, so clear the Serde
        // readiness cache alongside `headers_initialized`.
        #[cfg(any(test, feature = "serde"))]
        self.serde_cache.invalidate();
        self.cursor_start = NO_OFFSET;
        self.cursor_end = NO_OFFSET;
        self.failed ^= self.failed;
        // Restoring the cursor invalidates any staged record for it.
        self.invalidate_staged_record();
        // Only the x86 backend populates the mask cache.
        #[cfg(target_arch = "x86_64")]
        self.plain_mask_cache.invalidate();
    }

    /// Put the cursor back where [`Self::cursor_state`] found it.
    fn restore_cursor(&mut self, saved: CursorState) {
        self.location = saved.location;
        self.record_index = saved.record_index;
        // The fold tracks parsed records, so a speculative parse that is
        // rewound must give back the lines it counted along with the bytes.
        self.folded_upto = saved.folded_upto;
        self.folded_lines = saved.folded_lines;
        // A truncated speculative parse must not latch the first record width.
        self.expected_fields = saved.expected_fields;
        self.headers_initialized = saved.headers_initialized;
        // Rewinding may put the headers back out of reach, so clear the Serde
        // readiness cache alongside `headers_initialized`.
        #[cfg(any(test, feature = "serde"))]
        self.serde_cache.invalidate();
        self.cursor_start = saved.cursor_start;
        self.cursor_end = saved.cursor_end;
        self.cursor_index = saved.cursor_index;
        self.failed = saved.failed;
        // Restoring the cursor invalidates any staged record for it.
        self.invalidate_staged_record();
        #[cfg(target_arch = "x86_64")]
        self.plain_mask_cache.invalidate();
    }

    /// The earliest window offset the cursor still needs.
    ///
    /// Earlier bytes may be dropped after correcting the remaining offsets with
    /// [`Self::shift_window`].
    pub(crate) fn window_anchor(&self) -> usize {
        if let Some(prefix) = self.ignored_prefix() {
            self.cursor_start.min(prefix)
        } else {
            self.cursor_start.min(self.location)
        }
    }

    pub(crate) const fn ignored_prefix(&self) -> Option<usize> {
        if self.resume.ignored {
            Some(self.resume.scanned_to)
        } else if self.cursor_start == NO_OFFSET && self.resume.record_start != NO_OFFSET && self.resume.record_start > self.location {
            Some(self.resume.record_start)
        } else {
            None
        }
    }

    pub(crate) const fn has_data_checkpoint_at(&self, offset: usize) -> bool {
        !self.resume.ignored && self.resume.record_start == offset
    }

    /// The earliest byte an owned I/O window still needs.
    ///
    /// Unlike a push loan, an I/O refill has no caller-held tail. A checkpoint
    /// that already crossed ignored records may therefore drop the restored
    /// pre-skip location as well.
    #[cfg(any(test, feature = "std"))]
    pub(crate) fn io_window_anchor(&self) -> usize {
        let anchor = self.window_anchor();
        if {
            // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "an unpositioned ignored checkpoint has window_anchor == scanned_to >= record_start, so taking max(record_start) cannot change the anchor or any state")]
            self.cursor_start == NO_OFFSET && !self.resume.ignored
        } && self.resume.record_start != NO_OFFSET
        {
            anchor.max(self.resume.record_start)
        } else {
            anchor
        }
    }

    /// Give up the record the cursor is sitting on so its bytes may be dropped.
    ///
    /// [`Self::window_anchor`] deliberately holds a reported record back
    /// because a view may still be borrowing it. A front end that is about to
    /// swap the whole backing buffer has no way to keep those bytes, so it
    /// says here that nothing borrows them any more and the anchor collapses
    /// to the parse position. Calling this while a view is outstanding would
    /// hand that view a record the buffer no longer contains, so it is only
    /// sound where the borrow checker proves none is alive.
    pub(crate) fn release_positioned_record(&mut self) {
        self.cursor_start = NO_OFFSET;
        self.cursor_end = NO_OFFSET;
        self.invalidate_staged_record();
    }

    /// The byte a record ends on under the configured dialect.
    pub(crate) const fn record_terminator(&self) -> u8 {
        self.dialect.record_ending.byte()
    }

    /// How many bytes follow the record ending's lead byte.
    ///
    /// Zero for every single-byte ending, including `CrLf`, whose lead is its
    /// final `\n`.
    pub(crate) const fn record_ending_tail_len(&self) -> usize {
        self.dialect.ending_tail().as_slice().len()
    }

    /// Advance lazily over a window that may not end the stream.
    ///
    /// Defers settled record errors to the view: if the window already proves
    /// the offending record whole, positions on it and lets the view report the
    /// error; otherwise requests more input.
    // #[gamma::skip(parameter.default_shadow, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    pub(crate) fn advance_window_lazily<F: CsvFormat>(&mut self, input: &[u8], at_eof: bool) -> Result<Advance, Error> {
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if at_eof {
            return self.position_lazily::<F>(input);
        }

        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        ))]
        match self.try_advance_window_fast::<F>(input) {
            WindowFastOutcome::Record => return Ok(Advance::Record),
            WindowFastOutcome::NeedMore => return Ok(Advance::NeedMore),
            WindowFastOutcome::Fallback => {}
        }

        if !self.window_headers_ready(input)? {
            return Ok(Advance::NeedMore);
        }
        let saved = self.cursor_state();
        match self.speculate(|engine| engine.try_advance_window::<F>(input)) {
            Ok(Some(end)) if self.window_settled(input, end) => Ok(Advance::Record),
            Ok(_) => {
                self.rewind_to(saved);
                Ok(Advance::NeedMore)
            }
            Err(error) => self.rewind_or_position_lazily::<F>(saved, &error, input),
        }
    }

    /// Read the next windowed record directly into caller-owned storage.
    pub(crate) fn read_window_owned<F: CsvFormat>(
        &mut self,
        input: &[u8],
        at_eof: bool,
        output: &mut ByteRecord,
    ) -> Result<Advance, Error> {
        if at_eof {
            if !self.advance::<F>(input)? {
                return Ok(Advance::Done);
            }
            self.read_byte_record_into::<F>(input, output)?;
            self.release_positioned_record();
            return Ok(Advance::Record);
        }

        #[cfg(target_arch = "x86_64")]
        if self.short_window_needs_more::<F, false>(input) {
            return Ok(Advance::NeedMore);
        } else if self.can_read_window_owned_fast::<F>(input, output.storage())
            && self.try_read_window_owned_fast::<F>(input, output.storage_mut())
        {
            return Ok(Advance::Record);
        }

        let saved = self.chunk_cursor_state();
        match self.speculate(|engine| engine.try_read_window_owned::<F>(input, output)) {
            Ok(Some(end)) if self.window_settled(input, end) => {
                self.release_positioned_record();
                Ok(Advance::Record)
            }
            Ok(_) => {
                self.rewind_chunk(saved);
                Ok(Advance::NeedMore)
            }
            Err(error) => self.rewind_chunk_or_fail(saved, error, input.len()),
        }
    }

    pub(crate) fn read_window_text<F: CsvFormat>(&mut self, input: &[u8], at_eof: bool, output: &mut TextRecord) -> Result<Advance, Error> {
        if at_eof {
            if !self.advance::<F>(input)? {
                return Ok(Advance::Done);
            }
            self.read_text_record_into::<F>(input, output)?;
            self.release_positioned_record();
            return Ok(Advance::Record);
        }

        #[cfg(target_arch = "x86_64")]
        if self.short_window_needs_more::<F, true>(input) {
            return Ok(Advance::NeedMore);
        } else if self.can_read_window_owned_fast::<F>(input, output.storage())
            && let Some(commit) = output.try_refill_checked_with((&mut *self, input), WindowOwnedFastTextRefill::<F>(PhantomData))
        {
            self.commit_window_owned_fast(input, commit);
            return Ok(Advance::Record);
        }

        let saved = self.chunk_cursor_state();
        match self.speculate(|engine| engine.try_read_window_text::<F>(input, output)) {
            Ok(Some(end)) if self.window_settled(input, end) => {
                self.release_positioned_record();
                Ok(Advance::Record)
            }
            Ok(_) => {
                self.rewind_chunk(saved);
                Ok(Advance::NeedMore)
            }
            Err(error) => self.rewind_chunk_or_fail(saved, error, input.len()),
        }
    }

    fn prepare_window_owned_read<F: CsvFormat>(&mut self, input: &[u8]) -> Result<Option<usize>, Error> {
        if self.failed {
            return Err(self.error(input, ErrorKind::ParserFailed, self.location));
        }
        self.settle::<F>(input)?;
        if !self.position(input) {
            return Ok(None);
        }
        let record_start = self.location;
        if self.should_scan_resume(record_start) && self.window_lacks_record::<F>(input) {
            return Ok(None);
        }

        #[cfg(test)]
        self.note_window_parse(input, record_start);
        self.invalidate_staged_record();
        self.clear_terminated();
        Ok(Some(record_start))
    }

    fn try_read_window_owned<F: CsvFormat>(&mut self, input: &[u8], output: &mut ByteRecord) -> Result<Option<usize>, Error> {
        let Some(record_start) = self.prepare_window_owned_read::<F>(input)? else {
            return Ok(None);
        };
        let outcome = self.read_owned_positioned::<F>(input, output).map(|()| self.location);
        self.note_owned_record_end::<F>(input);
        self.checkpoint_after_parse(input, record_start, &outcome);
        outcome.map(Some)
    }

    fn try_read_window_text<F: CsvFormat>(&mut self, input: &[u8], output: &mut TextRecord) -> Result<Option<usize>, Error> {
        let Some(record_start) = self.prepare_window_owned_read::<F>(input)? else {
            return Ok(None);
        };
        let outcome = self.read_text_record_tracking::<F>(input, output).map(|()| self.location);
        self.note_owned_record_end::<F>(input);
        let outcome = match outcome {
            Err((error, can_extend)) if matches!(error.kind(), ErrorKind::InvalidUtf8(_)) => {
                if can_extend && !self.window_settled(input, self.location) {
                    self.seed_resume(record_start);
                    return Ok(None);
                }
                return Err(error);
            }
            other => other.map_err(|(error, _)| error),
        };
        self.checkpoint_after_parse(input, record_start, &outcome);
        outcome.map(Some)
    }

    /// The cold half of [`Self::advance_window_lazily`].
    #[cold]
    #[inline(never)]
    fn rewind_or_position_lazily<F: CsvFormat>(&mut self, saved: CursorState, error: &Error, input: &[u8]) -> Result<Advance, Error> {
        self.restore_cursor(saved);
        if truncated_by_window(error, input.len(), self.separator_lookahead()) {
            return Ok(Advance::NeedMore);
        }
        // The window settled the error, so the record carrying it is whole;
        // position on it without parsing and let the view raise it, exactly as
        // the slice parser does.
        self.position_lazily::<F>(input)
    }

    /// Note whether an owned parse that stopped at the window edge consumed a
    /// terminator.
    ///
    /// The general parser notes this itself as it parses, and it is the only
    /// parser that understands escapes, so its verdict stands: a terminator
    /// byte it took as escaped field content must not settle the record. The
    /// owned kernel leaves the verdict to be recovered from the bytes.
    #[inline]
    fn note_owned_record_end<F: CsvFormat>(&mut self, input: &[u8]) {
        if self.location == input.len() && !self.fmt_general_parsing::<F>() && self.ended_on_terminator::<F>(input) {
            self.note_terminated();
        }
    }

    /// Whether the record just parsed ended by consuming a terminator,
    /// recovered from the bytes immediately before the cursor.
    ///
    /// The whole separator has to be checked, not just its lead byte: a
    /// multi-byte record ending leaves its *tail* at the cursor, so comparing
    /// the final byte against the lead never matches and a properly terminated
    /// record is taken for an unterminated one. A record ending exactly at the
    /// window edge would then never be settled.
    ///
    /// The bytes cannot tell a terminator from whitespace that the owned
    /// parser skipped: a space after a delimiter under `skip_initial_space`,
    /// or a space or tab after a closing quote when trailing whitespace is
    /// permitted. When the terminator is such a byte, the record is never
    /// taken as terminated, and the cursor waits for more input instead.
    fn ended_on_terminator<F: CsvFormat>(&self, input: &[u8]) -> bool {
        let lead = self.fmt_terminator::<F>();
        if (lead == b' ' && self.fmt_skip_initial_space::<F>())
            || (matches!(lead, b' ' | b'\t') && self.fmt_permits_trailing_whitespace::<F>())
        {
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        }
        let tail = self.fmt_ending_tail::<F>();
        let Some(lead_at) = self.location.checked_sub(tail.width()) else {
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        };
        input.get(lead_at) == Some(&lead) && tail.confirms(&input[lead_at + 1..self.location])
    }

    /// Marks the current record as terminated.
    #[inline]
    pub(super) fn note_terminated(&mut self) {
        self.terminated = true;
    }

    #[inline]
    fn invalidate_staged_record(&mut self) {
        self.staged_valid ^= self.staged_valid;
    }

    /// Forget how the previously parsed record ended.
    #[inline]
    pub(super) fn clear_terminated(&mut self) {
        self.terminated ^= self.terminated;
    }

    /// Whether a record ending at `end` is whole however the stream continues.
    ///
    /// A record ending inside the window is whole. One at the edge is whole
    /// only if it consumed a terminator, which `terminated` tracks for cases
    /// like [`RecordEnding::CrLf`] where the final byte alone is ambiguous.
    fn window_settled(&self, input: &[u8], end: usize) -> bool {
        end < input.len() || self.terminated
    }

    /// Position on the next record without parsing it.
    fn position_lazily<F: CsvFormat>(&mut self, input: &[u8]) -> Result<Advance, Error> {
        self.advance::<F>(input)
            .map(|found| if found { Advance::Record } else { Advance::Done })
    }

    /// Position on the next record of a window that may not end the stream,
    /// parsing it eagerly.
    ///
    /// Used when record boundaries are only known after parsing, such as with
    /// comments or skipped blank records.
    pub(crate) fn advance_window_eagerly<F: CsvFormat>(&mut self, input: &[u8], at_eof: bool) -> Result<Advance, Error> {
        if !at_eof {
            if !self.window_headers_ready(input)? {
                return Ok(Advance::NeedMore);
            }
            let saved = self.cursor_state();
            return match self.speculate(|engine| engine.try_advance_window::<F>(input)) {
                Ok(Some(end)) if self.window_settled(input, end) => Ok(Advance::Record),
                Ok(_) => {
                    self.rewind_to(saved);
                    Ok(Advance::NeedMore)
                }
                Err(error) => self.rewind_or_fail(saved, error, input.len()),
            };
        }
        self.ensure_headers(input)?;
        self.settle::<F>(input)?;
        if !self.position(input) {
            return Ok(Advance::Done);
        }
        _ = self.materialize_full::<F>(input)?;
        Ok(Advance::Record)
    }

    /// Leave poisoned engines to positioning rather than mistaking their
    /// failure for an incomplete header at the window edge.
    #[inline]
    fn window_headers_ready(&mut self, input: &[u8]) -> Result<bool, Error> {
        if self.failed {
            return Ok(true);
        }
        self.headers_window(input, false)
    }

    /// Settle the header record against a window that may not end the stream.
    ///
    /// Returns whether the headers are resolved; settled errors are replayed
    /// through the lazy path so the report matches the slice parser.
    pub(crate) fn headers_window(&mut self, input: &[u8], at_eof: bool) -> Result<bool, Error> {
        if self.headers_initialized {
            return Ok(true);
        }
        if at_eof {
            self.ensure_headers(input)?;
            return Ok(self.headers_initialized);
        }

        let saved = self.cursor_state();
        match self.speculate(|engine| engine.ensure_headers_window(input)) {
            Ok(true) => Ok(self.headers_initialized),
            Ok(false) => {
                self.restore_cursor(saved);
                Ok(false)
            }
            Err(error) => {
                self.restore_cursor(saved);
                if error.kind() == ErrorKind::LocationOverflow {
                    self.failed = true;
                    return Err(error);
                }
                if self.error_truncated_by_window(&error, input.len()) {
                    return Ok(false);
                }
                Err(self.ensure_headers(input).expect_err("a settled header error must be reproducible"))
            }
        }
    }

    /// Skip `bytes` of window covering `records` whole records.
    ///
    /// The engine cannot check that `bytes` lands on a record boundary, so
    /// this is only sound behind a scan that found no quote in the span and
    /// located its record terminators, the way filter pushdown does. Such a
    /// span holds one line feed per record when that is the terminator, so
    /// the line tally advances with it instead of rescanning the span when the
    /// window is compacted.
    pub(crate) fn skip_records<F: CsvFormat>(&mut self, bytes: usize, records: u64) {
        let start = self.location;
        self.location = start.saturating_add(bytes);
        if self.folded_upto == start && self.fmt_terminator::<F>() == b'\n' {
            self.folded_lines = self.folded_lines.saturating_add(records);
            self.folded_upto = self.location;
        }
        self.record_index = self.record_index.saturating_add(records);
        self.cursor_start = NO_OFFSET;
        self.cursor_end = NO_OFFSET;
        self.resume = ResumeState::new();
    }

    /// Reposition onto a record boundary inside the current input.
    ///
    /// `record` is adopted verbatim, `line` is clamped to at least 1, and the
    /// line origin moves to `byte` so later lookups extend that count.
    pub(crate) fn seek_to(&mut self, byte: usize, line: u64, record: u64) {
        self.seek_to_exact(byte, line.max(1), record);
    }

    fn reset_cursor_position(&mut self, byte: usize, line: u64, record: u64) {
        self.location = byte;
        self.line_base = line;
        self.line_origin = byte;
        self.folded_upto = byte;
        self.folded_lines -= self.folded_lines;
        self.record_index = record;
        self.cursor_start = NO_OFFSET;
        self.cursor_index -= self.cursor_index;
        self.cursor_end = NO_OFFSET;
        self.resume = ResumeState::new();
        self.failed ^= self.failed;
        self.filter_backoff -= self.filter_backoff;
        self.clear_terminated();
    }

    pub(super) fn seek_to_exact(&mut self, byte: usize, line: u64, record: u64) {
        debug_assert!(line >= 1, "line numbers start at 1");
        self.reset_cursor_position(byte, line, record);
        #[cfg(target_arch = "x86_64")]
        self.plain_mask_cache.invalidate();
    }

    /// Reposition the cursor to a byte offset already buffered in the active window.
    #[cfg(all(any(test, feature = "std"), any(test, feature = "index")))]
    pub(crate) fn seek_within_window(&mut self, byte: usize, line: u64, record: u64) {
        self.reset_cursor_position(byte, line.max(1), record);
        self.invalidate_staged_record();
    }

    /// Restart the cursor over a fresh window at a new stream position.
    ///
    /// Seeks keep the header record, header lookup, and established field
    /// width.
    pub(crate) fn reset_position(&mut self, line: u64, record: u64) {
        self.reset_cursor_position(0, line.max(1), record);
        self.invalidate_staged_record();
        #[cfg(target_arch = "x86_64")]
        self.plain_mask_cache.invalidate();
    }

    /// Reapply the configured header policy from the start of the stream.
    #[cfg(any(test, feature = "std"))]
    pub(crate) fn reset_headers(&mut self) {
        if self.consume_first_record {
            self.header_record.take();
            self.headers_initialized ^= self.headers_initialized;
            self.on_headers_changed();
        }
        if self.field_count == FieldCount::MatchFirst {
            self.expected_fields = self.header_record.as_ref().map(ByteRecord::len);
        }
    }

    /// Whether a first-record field width still has to be established.
    pub(crate) fn needs_first_record_width(&self) -> bool {
        self.field_count == FieldCount::MatchFirst && self.expected_fields.is_none()
    }

    /// Before a slice seek, the first record may already be positioned but
    /// untouched. Parse at the current offset without advancing past it first.
    pub(crate) fn discover_first_record_width<F: CsvFormat>(&mut self, input: &[u8]) -> Result<(), Error> {
        if self.needs_first_record_width() {
            _ = self.fill_record_spans::<F>(input, false)?;
        }
        Ok(())
    }

    /// Fold the lines counted so far into the physical-line origin.
    ///
    /// Advancing the origin at known record boundaries keeps later line lookups
    /// scanning only the remaining suffix.
    #[cfg(any(test, feature = "index"))]
    pub(super) fn advance_line_origin(&mut self, byte: usize, line: u64) {
        if byte >= self.line_origin {
            self.line_base = line.max(1);
            self.line_origin = byte;
            self.folded_upto = byte;
            self.folded_lines -= self.folded_lines;
        }
    }

    /// Skip a leading byte-order mark once the start of the stream is in hand.
    ///
    /// Incremental windows cannot resolve the mark at construction time.
    pub(crate) fn skip_detected_bom(&mut self, input: &[u8]) {
        if self.location == 0 && input.starts_with(b"\xEF\xBB\xBF") {
            self.location = 3;
        }
    }

    /// Rebase the cursor before removing `by` bytes from the front of `window`.
    ///
    /// Pass the full pre-compaction `window` so counted newlines in the dropped
    /// prefix can be folded into `line_base` before the caller removes those
    /// `by` bytes from its buffer and continues with the retained suffix. Bytes
    /// before `line_origin` were never counted.
    pub(crate) fn shift_window(&mut self, window: &[u8], by: usize) {
        if by == 0 {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        self.plain_mask_cache.invalidate();
        let len = window.len();
        debug_assert!(by <= len, "cannot drop more bytes than the window holds");
        // Records fold their own newlines in as they are parsed, so the tally
        // usually answers this without a scan. It reaches past the drop point
        // whenever a window is compacted around a record that is already
        // positioned, which is what the io parsers do on every refill, and the
        // overshoot is bounded by one record.
        //
        // Whatever it reached past is also what the kept bytes carry forward,
        // so splitting the tally in two serves both without scanning twice.
        // Restarting it at the new origin instead would leave it one partial
        // record short of every record start from here on, and it would never
        // fold again for the rest of the stream.
        let (dropped, carried) = if self.folded_upto >= by && self.folded_upto <= len {
            if by >= self.line_origin {
                let overshot = count1(b'\n', &window[by..self.folded_upto]) as u64;
                (self.folded_lines.saturating_sub(overshot), Some(overshot))
            } else {
                // The drop stops short of the line in progress, so it gives up
                // no lines and the tally survives untouched.
                (0, Some(self.folded_lines))
            }
        } else {
            let counted = count1(b'\n', &window[self.line_origin.min(by)..by]) as u64;
            (counted, None)
        };

        self.line_base = self.line_base.saturating_add(dropped);
        self.line_origin = self.line_origin.saturating_sub(by);
        // A forward resume checkpoint can prove that an earlier restored
        // location is no longer needed, so compaction may drop past it.
        self.location = self.location.saturating_sub(by);
        if self.cursor_start != NO_OFFSET {
            self.cursor_start -= by;
        }
        if self.cursor_end != NO_OFFSET {
            self.cursor_end -= by;
        }
        self.shift_resume(by);
        if let Some(lines) = carried {
            self.folded_upto -= by;
            self.folded_lines = lines;
        } else {
            self.folded_upto = self.line_origin;
            self.folded_lines -= self.folded_lines;
        }
    }

    /// Move the resume checkpoint to track a window compacted by `by` bytes.
    ///
    /// Data checkpoints keep their whole record. Ignored comments only keep
    /// the unconfirmed terminator overlap and can continue after their marker
    /// has been dropped.
    fn shift_resume(&mut self, by: usize) {
        if self.resume.record_start == NO_OFFSET {
            return;
        }
        if self.resume.ignored && self.resume.record_start < by {
            // The marker itself may be dropped while its unterminated comment
            // remains live. Keep the continuation at the new window front.
            self.resume.record_start -= self.resume.record_start;
            self.resume.scanned_to = self.resume.scanned_to.saturating_sub(by);
            self.resume.field_start -= self.resume.field_start;
            return;
        }
        let retained_prefix = self.resume.record_start >= by && self.resume.scanned_to >= by;
        #[expect(
            unused_braces,
            clippy::blocks_in_conditions,
            reason = "the outer condition block isolates this equivalence from the genuine retained-record-start guard"
        )]
        if
        // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "valid data and ignored checkpoints have field_start >= record_start; retained_prefix proves record_start >= by, so the field subtraction is already safe and the extra guard cannot change state, errors or resources")]
        { retained_prefix && self.resume.field_start >= by } {
            self.resume.record_start -= by;
            self.resume.scanned_to -= by;
            self.resume.field_start -= by;
        } else {
            self.resume = ResumeState::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Dialect, Headers, Limits, ParserSettings, Recovery, Whitespace};
    use crate::error::Location;

    #[test]
    fn filter_caches_header_column_and_literal_skip_waits_for_headers() {
        let input = b"col1,col2\nval1,val2\nval3,val4\n";
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        let mut pending = None;
        // `skip_toward_literal` is a no-op before headers are initialized.
        assert_eq!(engine.skip_toward_literal(input, &Literal::new(*b"1"), &mut pending), 0);

        let pred = Predicate::equals("col1", "val3");
        assert!(engine.advance_with_filter::<Dynamic>(input, &pred).unwrap());
        let pred2 = Predicate::equals("col1", "nonexistent");
        assert!(!engine.advance_with_filter::<Dynamic>(input, &pred2).unwrap());
    }

    #[test]
    fn shift_window_and_line_origin_handle_zero_drop_fold_bounds_and_ignored_resume() {
        let input = b"col1,col2\nval1,val2\nval3,val4\n";
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));

        #[cfg(any(test, feature = "index"))]
        {
            engine.advance_line_origin(10, 2);
            engine.advance_line_origin(5, 1);
            assert_eq!((engine.line_origin, engine.line_base), (10, 2));
        }

        engine.shift_window(input, 0);
        engine.line_origin = 10;
        engine.folded_upto = 5;
        engine.shift_window(input, 3);
        engine.folded_upto = 2;
        engine.shift_window(input, 5);
        engine.resume = ResumeState {
            record_start: 2,
            scanned_to: 10,
            field_start: 2,
            in_quotes: false,
            ignored: true,
            retry_scan: false,
        };
        engine.shift_window(input, 5);
        assert_eq!(
            (engine.resume.record_start, engine.resume.scanned_to, engine.resume.field_start),
            (0, 5, 0)
        );
    }

    #[test]
    fn advance_settles_unviewed_records_and_window_eof_paths_return_done() {
        let mut engine_settle = Engine::from_config(b"a,b\nc,d\ne,f\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(engine_settle.advance::<crate::format::Csv>(b"a,b\nc,d\ne,f\n").unwrap());
        assert!(engine_settle.advance::<crate::format::Csv>(b"a,b\nc,d\ne,f\n").unwrap());
        assert!(engine_settle.advance::<crate::format::Csv>(b"a,b\nc,d\ne,f\n").unwrap());
        assert!(!engine_settle.advance::<crate::format::Csv>(b"a,b\nc,d\ne,f\n").unwrap());

        let mut eager_engine = Engine::from_config(b"a,b\nc,d\n", ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert_eq!(
            eager_engine.advance_window_eagerly::<Dynamic>(b"a,b\nc,d\n", true).unwrap(),
            Advance::Record
        );
        assert_eq!(
            eager_engine.advance_window_eagerly::<Dynamic>(b"a,b\nc,d\n", true).unwrap(),
            Advance::Done
        );

        let mut eof_own = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut eof_rec = ByteRecord::new();
        assert_eq!(
            eof_own.read_window_owned::<Dynamic>(b"", true, &mut eof_rec).unwrap(),
            Advance::Done
        );
    }

    #[test]
    #[should_panic(expected = "no current record")]
    fn test_rewind_to_current_unpositioned() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.cursor_start = NO_OFFSET;
        engine.rewind_to_current();
    }

    #[test]
    fn window_scan_and_settlement_handle_boundary_edge_cases() {
        let input = b"col1,col2\nval1,val2\n";
        let mut unheaded = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        unheaded.headers_initialized = false;
        assert!(unheaded.ensure_headers_window(input).unwrap());

        let engine_loc0 = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(!engine_loc0.ended_on_terminator::<Dynamic>(input));

        let stray_input = b"abc\"def";
        let mut strict_engine = Engine::from_config_windowed(stray_input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        strict_engine.resume = ResumeState::fresh(0);
        assert!(!strict_engine.window_lacks_record::<Dynamic>(stray_input));

        let ws_input = b"\"abc\"   ";
        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        settings.syntax = Syntax::Compatible(Recovery::PERMISSIVE);
        let mut ws_engine = Engine::from_config_windowed(ws_input, settings);
        ws_engine.resume = ResumeState::fresh(0);
        assert!(!ws_engine.window_lacks_record::<Dynamic>(ws_input));

        #[cfg(all(any(test, feature = "index"), any(test, feature = "multibyte")))]
        {
            let multi_del_input = b"\"abc\":x";
            let dialect = Dialect::new(b':', b'"', RecordEnding::Newline, Escape::DoubleQuote)
                .unwrap()
                .tails(crate::config::Tail::of(b"::"), crate::config::Tail::EMPTY)
                .unwrap();
            let mut multi_engine = Engine::from_config_windowed(multi_del_input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
            multi_engine.resume = ResumeState {
                record_start: 0,
                scanned_to: 1,
                field_start: 0,
                in_quotes: true,
                ignored: false,
                retry_scan: true,
            };
            assert!(!multi_engine.window_lacks_record::<Dynamic>(multi_del_input));
        }

        let mut test_eng = Engine::from_config(b"a,b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(test_eng.record_ending_tail_len(), 0);
        assert!(!test_eng.window_settled(b"a,b", 3));
        test_eng.terminated = true;
        assert!(test_eng.window_settled(b"a,b", 3));
    }

    #[test]
    fn cursor_positioning_bom_and_header_reset_helpers_update_state() {
        let mut engine = Engine::from_config(b"a,b\n", ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        engine.skip_records::<Dynamic>(4, 1);
        assert_eq!((engine.location, engine.record_index), (4, 1));

        engine.reset_position(2, 5);
        assert_eq!((engine.location, engine.record_index), (0, 5));

        engine.field_count = FieldCount::MatchFirst;
        assert!(engine.needs_first_record_width());
        #[cfg(any(test, feature = "std"))]
        {
            engine.reset_headers();
            assert!(!engine.headers_initialized);

            let mut match_eng = Engine::from_config(b"h1,h2\nv1,v2\n", ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
            match_eng.field_count = FieldCount::MatchFirst;
            assert!(match_eng.advance::<Dynamic>(b"h1,h2\nv1,v2\n").unwrap());
            match_eng.reset_headers();
            assert!(!match_eng.headers_initialized);
        }

        let bom_input = b"\xEF\xBB\xBFa,b\n";
        let mut bom_engine = Engine::from_config(bom_input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        bom_engine.skip_detected_bom(bom_input);
        assert_eq!(bom_engine.location, 3);

        let win_input = b"col1,col2\nval1,val2\n";
        let mut win_engine = Engine::from_config_windowed(win_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(win_engine.headers_window(win_input, true).unwrap());
        assert_eq!(
            win_engine.advance_window_lazily::<Dynamic>(win_input, true).unwrap(),
            Advance::Record
        );

        let mut out_rec = ByteRecord::new();
        let mut own_engine = Engine::from_config_windowed(b"v1,v2\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(
            own_engine.read_window_owned::<Dynamic>(b"v1,v2\n", true, &mut out_rec).unwrap(),
            Advance::Record
        );
        assert_eq!(out_rec.len(), 2);
        own_engine.seek_to(0, 1, 0);
        assert_eq!((own_engine.location, own_engine.record_index), (0, 0));
    }

    #[test]
    fn poisoned_engine_rejects_all_advance_and_window_read_entry_points() {
        let input = b"col1,col2\nval1,val2\n";
        let pred_fail = Predicate::equals("col1", "val1");
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        engine.failed = true;
        let mut out = ByteRecord::new();
        assert_eq!(engine.advance::<Dynamic>(input).unwrap_err().kind(), ErrorKind::ParserFailed);
        assert_eq!(
            engine.advance_with_filter::<Dynamic>(input, &pred_fail).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );
        assert_eq!(
            engine.try_advance_window::<Dynamic>(input).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );
        assert_eq!(
            engine.try_read_window_owned::<Dynamic>(input, &mut out).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );
        assert_eq!(
            engine.advance_window_eagerly::<Dynamic>(input, true).unwrap_err().kind(),
            ErrorKind::ParserFailed
        );
    }

    #[test]
    fn settle_and_header_errors_propagate_across_cursor_entry_points() {
        let pred_fail = Predicate::equals("col1", "val1");
        let malformed = b"ok1,ok2\n\"bad unterminated\n";

        let position_on_malformed = |windowed: bool| {
            let settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
            let mut eng = if windowed {
                Engine::from_config_windowed(malformed, settings)
            } else {
                Engine::from_config(malformed, settings)
            };
            assert!(eng.advance::<Dynamic>(malformed).unwrap());
            assert!(eng.advance::<Dynamic>(malformed).unwrap());
            eng
        };

        assert_eq!(
            position_on_malformed(false).advance::<Dynamic>(malformed).unwrap_err().kind(),
            ErrorKind::UnterminatedQuotedField
        );
        assert_eq!(
            position_on_malformed(false)
                .advance_with_filter::<Dynamic>(malformed, &pred_fail)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
        assert_eq!(
            position_on_malformed(true)
                .try_advance_window::<Dynamic>(malformed)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
        assert_eq!(
            position_on_malformed(true)
                .try_read_window_owned::<Dynamic>(malformed, &mut ByteRecord::new())
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
        assert_eq!(
            position_on_malformed(true)
                .advance_window_eagerly::<Dynamic>(malformed, true)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );

        let bad_header = b"\"bad header\n";
        let headed = || ParserSettings::headed(Dialect::default(), Limits::DEFAULT);
        assert_eq!(
            Engine::from_config(bad_header, headed())
                .advance::<Dynamic>(bad_header)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
        assert_eq!(
            Engine::from_config(bad_header, headed())
                .advance_with_filter::<Dynamic>(bad_header, &pred_fail)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
        assert_eq!(
            Engine::from_config_windowed(bad_header, headed())
                .advance_window_eagerly::<Dynamic>(bad_header, true)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
        assert_eq!(
            Engine::from_config_windowed(bad_header, headed())
                .read_window_owned::<Dynamic>(bad_header, true, &mut ByteRecord::new())
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );
    }

    fn scan_config() -> WindowScanConfig {
        WindowScanConfig {
            quoting: true,
            delimiter: b',',
            delimiter_tail: crate::config::Tail::EMPTY,
            quote: b'"',
            terminator: b'\n',
            ending_tail: crate::config::Tail::EMPTY,
            crlf: false,
            escape: Escape::DoubleQuote,
            permits_unquoted_quotes: false,
            permits_any_backslash: false,
            permits_trailing_ws: false,
            skip_initial_space: false,
            max_record: 64,
            max_field: 64,
        }
    }

    #[test]
    fn mysql_window_scanning_recognizes_unquoted_escaped_endings() {
        let config = WindowScanConfig {
            quoting: false,
            escape: Escape::Mysql,
            ..scan_config()
        };
        let (lacks_record, _) = scan(b"first\\\nsecond\n", config);
        assert!(!lacks_record);
    }

    fn scan(input: &[u8], config: WindowScanConfig) -> (bool, ResumeState) {
        scan_from(input, config, ResumeState::fresh(0))
    }

    fn scan_from(input: &[u8], config: WindowScanConfig, resume: ResumeState) -> (bool, ResumeState) {
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.resume = resume;
        let lacks_record = engine.window_lacks_record_runtime(input, config);
        (lacks_record, engine.resume)
    }

    fn assert_resume(resume: ResumeState, record_start: usize, scanned_to: usize, field_start: usize, in_quotes: bool) {
        assert_eq!(resume.record_start, record_start);
        assert_eq!(resume.scanned_to, scanned_to);
        assert_eq!(resume.field_start, field_start);
        assert_eq!(resume.in_quotes, in_quotes);
        assert!(!resume.ignored);
    }

    #[test]
    fn boundary_scan_tracks_plain_fields_quotes_and_record_endings() {
        let (lacks, resume) = scan(b"abc", scan_config());
        assert!(lacks);
        assert_resume(resume, 0, 3, 0, false);

        let (lacks, resume) = scan(b"a,b", scan_config());
        assert!(lacks);
        assert_resume(resume, 0, 3, 2, false);

        let (lacks, resume) = scan(b"a,b\n", scan_config());
        assert!(!lacks);
        assert_resume(resume, 0, 0, 0, false);

        let (lacks, resume) = scan(b"\"abc", scan_config());
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, true);

        let (lacks, _) = scan(b"a\"bc", scan_config());
        assert!(!lacks);
        let mut compatible = scan_config();
        compatible.permits_unquoted_quotes = true;
        let (lacks, resume) = scan(b"a\"bc", compatible);
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, false);

        let mut unquoted = scan_config();
        unquoted.quoting = false;
        let (lacks, resume) = scan(b"\"abc", unquoted);
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, false);

        let mut custom = scan_config();
        custom.delimiter = b';';
        custom.quote = b'\'';
        custom.terminator = b'!';
        let (lacks, resume) = scan(b"a;b", custom);
        assert!(lacks);
        assert_resume(resume, 0, 3, 2, false);
        let (lacks, _) = scan(b"a;b!", custom);
        assert!(!lacks);

        let mut crlf = scan_config();
        crlf.crlf = true;
        let (lacks, _) = scan(b"a\rb", crlf);
        assert!(!lacks);
        let (lacks, resume) = scan(b"a\rb", scan_config());
        assert!(lacks);
        assert_resume(resume, 0, 3, 0, false);
    }

    #[test]
    fn boundary_scan_handles_escaped_and_closed_quotes_exactly() {
        let (lacks, resume) = scan(b"\"a\"\"b", scan_config());
        assert!(lacks);
        assert_resume(resume, 0, 5, 0, true);

        let (lacks, resume) = scan(b"\"a\",b", scan_config());
        assert!(lacks);
        assert_resume(resume, 0, 5, 4, false);

        let mut whitespace = scan_config();
        whitespace.permits_trailing_ws = true;
        let (lacks, resume) = scan(b"\"a\"  ,b", whitespace);
        assert!(lacks);
        assert_resume(resume, 0, 7, 6, false);
        let (lacks, resume) = scan(b"\"a\"   ,b", whitespace);
        assert!(lacks);
        assert_resume(resume, 0, 8, 7, false);
        let (lacks, _) = scan(b"\"a\"  ,b", scan_config());
        assert!(!lacks);
        let (lacks, _) = scan(b"\"a\"  ", whitespace);
        assert!(!lacks);

        let mut backslash = scan_config();
        backslash.escape = Escape::Backslash(b'\\');
        let (lacks, resume) = scan(b"\"a\\\"b", backslash);
        assert!(lacks);
        assert_resume(resume, 0, 5, 0, true);
        let (lacks, resume) = scan(b"\"a\\", backslash);
        assert!(lacks);
        assert_resume(resume, 0, 2, 0, true);
        let (lacks, _) = scan(b"\"a\\q", backslash);
        assert!(!lacks);
        backslash.permits_any_backslash = true;
        let (lacks, resume) = scan(b"\"a\\q", backslash);
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, true);

        let mut unquoted_escape = scan_config();
        unquoted_escape.escape = Escape::Unquoted(b'\\');
        let (lacks, resume) = scan(b"a\\,b", unquoted_escape);
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, false);
        let (lacks, resume) = scan(b"a\\", unquoted_escape);
        assert!(lacks);
        assert_resume(resume, 0, 1, 0, false);

        let (lacks, resume) = scan(b"\\x", unquoted_escape);
        assert!(lacks);
        assert_resume(resume, 0, 2, 0, false);

        let mut unquoted_in_quotes = scan_config();
        unquoted_in_quotes.escape = Escape::Unquoted(b'\\');
        let (lacks, resume) = scan(b"\"a\\q", unquoted_in_quotes);
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, true);

        let mut custom_quote = scan_config();
        custom_quote.quote = b'\'';
        let (lacks, resume) = scan_from(
            b"xxa'",
            custom_quote,
            ResumeState {
                record_start: 2,
                scanned_to: 2,
                field_start: 2,
                in_quotes: true,
                ignored: false,
                retry_scan: true,
            },
        );
        assert!(lacks);
        assert_resume(resume, 2, 3, 2, true);

        custom_quote.escape = Escape::Backslash(b'\\');
        let (lacks, resume) = scan_from(
            b"xxa'",
            custom_quote,
            ResumeState {
                record_start: 2,
                scanned_to: 2,
                field_start: 2,
                in_quotes: true,
                ignored: false,
                retry_scan: true,
            },
        );
        assert!(lacks);
        assert_resume(resume, 2, 3, 2, true);

        let (lacks, resume) = scan_from(b"xx\"a\"", scan_config(), ResumeState::fresh(2));
        assert!(lacks);
        assert_resume(resume, 2, 4, 2, true);
    }

    #[test]
    fn boundary_scan_honors_record_and_field_limits_at_both_edges() {
        let mut record_limited = scan_config();
        record_limited.max_record = 3;
        record_limited.max_field = 64;
        let (lacks, resume) = scan(b"abcd", record_limited);
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, false);
        let (lacks, resume) = scan(b"abcde", record_limited);
        assert!(!lacks);
        assert_resume(resume, 0, 0, 0, false);

        let mut field_limited = scan_config();
        field_limited.max_record = 64;
        field_limited.max_field = 2;
        let (lacks, resume) = scan(b"a,bcd", field_limited);
        assert!(lacks);
        assert_resume(resume, 0, 5, 2, false);
        let (lacks, resume) = scan(b"a,bcde", field_limited);
        assert!(!lacks);
        assert_resume(resume, 0, 0, 0, false);
    }

    #[test]
    fn skip_initial_space_only_opens_interior_fields_after_all_spaces() {
        let mut config = scan_config();
        config.skip_initial_space = true;

        let (lacks, resume) = scan(b"a,  \"b", config);
        assert!(lacks);
        assert_resume(resume, 0, 6, 4, true);

        let (lacks, _) = scan(b"  \"b", config);
        assert!(!lacks);
        let (lacks, _) = scan(b"a, \t\"b", config);
        assert!(!lacks);
        let (lacks, _) = scan(b"a,x  \"b", config);
        assert!(!lacks);

        let (lacks, resume) = scan_from(b"xxa,   \"b", config, ResumeState::fresh(2));
        assert!(lacks);
        assert_resume(resume, 2, 9, 7, true);
    }

    #[cfg(any(test, feature = "multibyte"))]
    #[test]
    fn boundary_scan_confirms_complete_multibyte_separators() {
        let mut config = scan_config();
        config.delimiter = b':';
        config.delimiter_tail = crate::config::Tail::of(b"::");

        let (lacks, resume) = scan(b"a::b", config);
        assert!(lacks);
        assert_resume(resume, 0, 4, 3, false);
        let (lacks, resume) = scan(b"a:xb", config);
        assert!(lacks);
        assert_resume(resume, 0, 4, 0, false);
        let (lacks, _) = scan(b"a:\nX", config);
        assert!(!lacks);
        let (lacks, resume) = scan(b"a:", config);
        assert!(lacks);
        assert_resume(resume, 0, 1, 0, false);
        let (lacks, resume) = scan(b"a::", config);
        assert!(lacks);
        assert_resume(resume, 0, 3, 3, false);

        let (lacks, resume) = scan(b"\"a\"::b", config);
        assert!(lacks);
        assert_resume(resume, 0, 6, 5, false);
        let (lacks, resume) = scan(b"\"a\":", config);
        assert!(lacks);
        assert_resume(resume, 0, 2, 0, true);

        config.terminator = b'!';
        config.ending_tail = crate::config::Tail::of(b"!!!");
        let (lacks, _) = scan(b"a!!!b", config);
        assert!(!lacks);
        let (lacks, resume) = scan(b"a!!xb", config);
        assert!(lacks);
        assert_resume(resume, 0, 5, 0, false);

        config.crlf = true;
        config.terminator = b'\n';
        config.ending_tail = crate::config::Tail::of(b"\nX");
        let (lacks, _) = scan(b"a\r", config);
        assert!(!lacks);
        let (lacks, resume) = scan(b"a\n", config);
        assert!(lacks);
        assert_resume(resume, 0, 1, 0, false);

        config.crlf = false;
        config.delimiter = b',';
        config.delimiter_tail = crate::config::Tail::EMPTY;
        config.ending_tail = crate::config::Tail::of(b"\nx");
        let (lacks, resume) = scan(b"a\n,", config);
        assert!(lacks);
        assert_resume(resume, 0, 3, 3, false);
    }

    #[test]
    fn boundary_scan_without_quoting_uses_exact_structural_bytes() {
        let mut config = scan_config();
        config.quoting = false;
        config.delimiter = b';';
        config.terminator = b'!';

        let (lacks, resume) = scan(b"a;b", config);
        assert!(lacks);
        assert_resume(resume, 0, 3, 2, false);
        let (lacks, _) = scan(b"a!b", config);
        assert!(!lacks);
        let (lacks, resume) = scan(b"a,b", config);
        assert!(lacks);
        assert_resume(resume, 0, 3, 0, false);
    }

    #[test]
    fn cursor_position_rewind_and_settle_preserve_exact_indices() {
        let input = b" a \nnext\n";
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.trim = Whitespace::HEADERS;
        let mut engine = Engine::from_config(input, settings);
        engine.cursor_start = 0;
        engine.cursor_index = 7;
        engine.location = 0;
        engine.record_index = 99;
        engine.settle::<Dynamic>(input).expect("positioned record settles");
        assert_eq!(engine.record_index, 8);
        assert_eq!(engine.spans.get(input, 0), Some(&b" a "[..]));

        engine.cursor_start = engine.location;
        engine.cursor_index = 2;
        engine.record_index = 11;
        engine.rewind_to_current();
        assert_eq!(engine.record_index, 11);

        engine.cursor_start = 0;
        engine.cursor_index = 3;
        engine.location = 4;
        engine.record_index = 12;
        engine.rewind_to_current();
        assert_eq!(engine.location, 0);
        assert_eq!(engine.record_index, 3);
    }

    #[test]
    fn positioning_uses_valid_resume_points_and_clears_eof_cursor() {
        let input = b"first\nsecond\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.resume = ResumeState::fresh(6);
        assert!(engine.position(input));
        assert_eq!(engine.location, 0);

        engine.skips_records = true;
        engine.location = 0;
        engine.resume = ResumeState::fresh(6);
        assert!(engine.position(input));
        assert_eq!(engine.location, 6);
        assert_eq!(engine.cursor_start, 6);

        engine.location = 4;
        engine.resume = ResumeState::fresh(4);
        assert!(engine.position(input));
        assert_eq!(engine.location, 4);

        engine.location = 5;
        engine.resume = ResumeState::fresh(4);
        assert!(engine.position(input));
        assert_eq!(engine.location, 5);

        engine.location = 0;
        engine.resume = ResumeState::fresh(input.len());
        assert!(!engine.position(input));
        assert_eq!(engine.location, input.len());

        engine.location = 0;
        engine.resume = ResumeState::ignored(6, 8);
        assert!(engine.position(input));
        assert_eq!(engine.location, 0);

        engine.location = input.len();
        engine.cursor_start = 1;
        assert!(!engine.position(input));
        assert_eq!(engine.cursor_start, NO_OFFSET);
    }

    #[test]
    fn filter_resolution_skip_state_and_cursor_ranges_are_exact() {
        let input = b"left,right\nno,0\nyes,1\n";
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        engine.staged_valid = true;
        let predicate = Predicate::equals("left", "yes");
        assert!(
            engine
                .advance_with_filter::<Dynamic>(input, &predicate)
                .expect("matching record is found")
        );
        assert_eq!(engine.cached_filter_column(b"left"), Some(0));
        assert_eq!(engine.cursor_start, 16);
        assert_eq!(engine.cursor_end, input.len());
        assert_eq!(engine.cursor_index, 2);
        assert!(!engine.staged_valid);
        assert_eq!(engine.field::<Dynamic>(input, 1).unwrap(), Some(&b"1"[..]));

        engine.cursor_start = 4;
        let missing = Predicate::equals("missing", "x");
        assert!(
            !engine
                .advance_with_filter::<Dynamic>(input, &missing)
                .expect("a missing header matches nothing")
        );
        assert_eq!(engine.cursor_start, NO_OFFSET);

        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.dialect.comment = Some(b'#');
        settings.blank_records = BlankRecords::Skip;
        let ignored = b"# comment\n\nno\nmatch\n";
        let mut engine = Engine::from_config(ignored, settings);
        let predicate = Predicate::equals(0, "match");
        assert!(
            engine
                .advance_with_filter::<Dynamic>(ignored, &predicate)
                .expect("ignored records are skipped before filtering")
        );
        assert_eq!(engine.cursor_start, 14);
        assert_eq!(engine.cursor_end, ignored.len());
        assert_eq!(engine.cursor_index, 1);
        assert_eq!(engine.field::<Dynamic>(ignored, 0).unwrap(), Some(&b"match"[..]));

        let padded = b" padded \n";
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.trim = Whitespace::HEADERS;
        let mut engine = Engine::from_config(padded, settings);
        let predicate = Predicate::equals(0, " padded ");
        assert!(
            engine
                .advance_with_filter::<Dynamic>(padded, &predicate)
                .expect("data records must not use header trimming")
        );
        assert_eq!(engine.field::<Dynamic>(padded, 0).unwrap(), Some(&b" padded "[..]));
    }

    #[test]
    fn literal_skip_backoff_and_pending_boundaries_are_deterministic() {
        let input = b"a\nb\nneedle\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut pending = None;
        engine.skip_toward_literal(input, &Literal::new(*b"needle"), &mut pending);
        assert_eq!(engine.location, 4);
        assert_eq!(engine.record_index, 2);
        assert_eq!(engine.filter_backoff, 0);
        assert_eq!(pending, Some(4));

        engine.filter_backoff = 3;
        engine.skip_toward_literal(input, &Literal::new(*b"needle"), &mut pending);
        assert_eq!(engine.filter_backoff, 3);

        engine.location = 5;
        engine.skip_toward_literal(input, &Literal::new(*b"needle"), &mut pending);
        assert_eq!(engine.filter_backoff, 2);
        assert_eq!(pending, Some(4));
        engine.skip_toward_literal(input, &Literal::new(*b"needle"), &mut pending);
        assert_eq!(engine.filter_backoff, 1);
        engine.skip_toward_literal(input, &Literal::new(*b"needle"), &mut pending);
        assert_eq!(engine.filter_backoff, 0);
        assert_eq!(engine.location, 5);
        assert_eq!(pending, Some(4));

        let mut no_skip = Engine::from_config(b"needle\n", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut no_skip_pending = None;
        no_skip.skip_toward_literal(b"needle\n", &Literal::new(*b"needle"), &mut no_skip_pending);
        assert_eq!(no_skip.location, 0);
        assert_eq!(no_skip.filter_backoff, FILTER_BACKOFF);
        assert_eq!(no_skip_pending, Some(0));

        let mut headed = Engine::from_config(b"h\nneedle\n", ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        let mut blocked = None;
        let blocked_at = headed.skip_toward_literal(b"h\nneedle\n", &Literal::new(*b"needle"), &mut blocked);
        assert_eq!(blocked_at, 0);
        assert_eq!(headed.location, 0);
        assert_eq!(headed.filter_backoff, 0);
        assert_eq!(blocked, None);
    }

    #[test]
    fn resume_checkpointing_distinguishes_complete_edge_and_interior_records() {
        let input = b"abc";
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.resume = ResumeState::new();
        engine.checkpoint_after_parse(input, 0, &Ok(input.len()));
        assert_resume(engine.resume, 0, 0, 0, false);

        engine.resume.scanned_to = 2;
        engine.checkpoint_after_parse(input, 0, &Ok(input.len()));
        assert_eq!(engine.resume.scanned_to, 2);

        engine.resume = ResumeState::new();
        engine.checkpoint_after_parse(input, 0, &Ok(2));
        assert_eq!(engine.resume.record_start, NO_OFFSET);

        engine.terminated = true;
        engine.checkpoint_after_parse(input, 0, &Ok(input.len()));
        assert_eq!(engine.resume.record_start, NO_OFFSET);

        engine.resume = ResumeState::fresh(1);
        engine.seed_resume(1);
        assert_eq!(engine.resume.record_start, 1);
        assert_eq!(engine.resume.scanned_to, 1);
        engine.seed_resume(2);
        assert_resume(engine.resume, 2, 2, 2, false);

        let location = |byte| Location {
            byte,
            line: 1,
            record: 0,
            field: 0,
        };
        engine.terminated = false;
        engine.resume = ResumeState::new();
        let settled = Err(Error::new(ErrorKind::UnexpectedQuote, location(1)));
        engine.checkpoint_after_parse(input, 0, &settled);
        assert_eq!(engine.resume.record_start, NO_OFFSET);

        engine.resume = ResumeState::new();
        let edge = Err(Error::new(ErrorKind::UnexpectedQuote, location(2)));
        engine.checkpoint_after_parse(input, 0, &edge);
        assert_resume(engine.resume, 0, 0, 0, false);
    }

    #[test]
    fn staged_window_records_and_error_locations_use_exact_offsets() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.staged_form_owned = true;
        assert_eq!(engine.try_advance_window::<Dynamic>(input).unwrap(), Some(input.len()));
        assert!(engine.staged_valid);
        assert_eq!(engine.cursor_end, input.len());
        assert_eq!(engine.staged_record.as_ref().and_then(|record| record.get(0)), Some(&b"a"[..]));

        let malformed = b"a\"x";
        let mut invalidated = Engine::from_config_windowed(malformed, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert!(invalidated.position(malformed));
        invalidated.staged_valid = true;
        invalidated.stage_owned::<Dynamic>(malformed).unwrap_err();
        assert!(!invalidated.staged_valid);

        let mut failed = Engine::from_config_windowed(b"xx", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        failed.location = 1;
        failed.failed = true;
        let error = failed
            .try_advance_window::<Dynamic>(b"xx")
            .expect_err("poisoned cursor reports its exact location");
        assert_eq!(error.location().byte, 1);

        let error = failed
            .advance::<Dynamic>(b"xx")
            .expect_err("ordinary advance reports the same exact location");
        assert_eq!(error.location().byte, 1);
    }

    #[test]
    fn lazy_and_eager_windows_distinguish_edge_retries_and_interior_records() {
        let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);

        let mut lazy_edge = Engine::from_config_windowed(b"\"a\"\r", settings.clone());
        assert_eq!(
            lazy_edge.advance_window_lazily::<Dynamic>(b"\"a\"\r", false).unwrap(),
            Advance::NeedMore
        );
        assert_eq!(lazy_edge.location, 0);

        let mut eager_edge = Engine::from_config_windowed(b"\"a\"\r", settings.clone());
        assert_eq!(
            eager_edge.advance_window_eagerly::<Dynamic>(b"\"a\"\r", false).unwrap(),
            Advance::NeedMore
        );
        assert_eq!(eager_edge.location, 0);

        let settled = b"a\"x";
        let mut lazy_settled = Engine::from_config_windowed(settled, settings.clone());
        assert_eq!(
            lazy_settled.advance_window_lazily::<Dynamic>(settled, false).unwrap(),
            Advance::Record
        );
        assert_eq!(lazy_settled.cursor_start, 0);

        let mut eager_settled = Engine::from_config_windowed(settled, settings.clone());
        let error = eager_settled
            .advance_window_eagerly::<Dynamic>(settled, false)
            .expect_err("interior malformed byte is settled");
        assert_eq!(error.location().byte, 1);

        let interior = b"a\nb";
        let mut eager_record = Engine::from_config_windowed(interior, settings.clone());
        assert_eq!(
            eager_record.advance_window_eagerly::<Dynamic>(interior, false).unwrap(),
            Advance::Record
        );
        assert_eq!(eager_record.cursor_start, 0);
        assert_eq!(eager_record.cursor_end, 2);

        let mut failed = Engine::from_config_windowed(b"xx", settings);
        failed.location = 1;
        failed.failed = true;
        let error = failed
            .advance_window_eagerly::<Dynamic>(b"xx", true)
            .expect_err("eager EOF reports the poisoned cursor");
        assert_eq!(error.location().byte, 1);
    }

    #[test]
    fn growing_header_windows_defer_data_until_the_header_is_complete() {
        type AdvanceWindow = fn(&mut Engine, &[u8], bool) -> Result<Advance, Error>;
        let input = b"first,second\none,two\nnext";
        let modes: [AdvanceWindow; 2] = [Engine::advance_window_lazily::<Dynamic>, Engine::advance_window_eagerly::<Dynamic>];
        for advance in modes {
            let mut engine = Engine::from_config_windowed(&input[..4], ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
            assert_eq!(advance(&mut engine, &input[..4], false).unwrap(), Advance::NeedMore);
            assert!(!engine.headers_initialized);
            assert_eq!(engine.location, 0);
            assert_eq!(advance(&mut engine, input, false).unwrap(), Advance::Record);
            engine.materialize_full::<Dynamic>(input).expect("data fields");
            assert_eq!(engine.spans.get(input, 0), Some(b"one".as_slice()));
            assert_eq!(engine.spans.get(input, 1), Some(b"two".as_slice()));
        }
        let mut partial = Engine::from_config_windowed(&input[..4], ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        assert_eq!(partial.try_advance_window::<Dynamic>(&input[..4]).unwrap(), None);
        assert!(!partial.headers_initialized);
        assert_eq!(partial.location, 4);
    }

    #[test]
    fn restore_helpers_replace_every_speculative_cursor_field() {
        let mut engine = Engine::from_config_windowed(b"a,b\n", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.location = 9;
        engine.record_index = 10;
        engine.folded_upto = 9;
        engine.folded_lines = 11;
        engine.expected_fields = Some(12);
        engine.headers_initialized = true;
        engine.cursor_start = 2;
        engine.cursor_end = 8;
        engine.failed = true;
        engine.staged_valid = true;
        #[cfg(any(test, feature = "serde"))]
        {
            engine.serde_cache.sync(None);
        }

        engine.restore_chunk_cursor(ChunkCursorState {
            location: 4,
            record_index: 5,
            folded_lines: 6,
            expected_fields: Some(3),
            headers_initialized: false,
        });
        assert_eq!(engine.location, 4);
        assert_eq!(engine.record_index, 5);
        assert_eq!(engine.folded_upto, 4);
        assert_eq!(engine.folded_lines, 6);
        assert_eq!(engine.expected_fields, Some(3));
        assert!(!engine.headers_initialized);
        assert_eq!(engine.cursor_start, NO_OFFSET);
        assert_eq!(engine.cursor_end, NO_OFFSET);
        assert!(!engine.failed);
        assert!(!engine.staged_valid);
        #[cfg(any(test, feature = "serde"))]
        assert!(!engine.serde_cache.is_ready());

        engine.location = 20;
        engine.record_index = 21;
        engine.folded_upto = 22;
        engine.folded_lines = 23;
        engine.expected_fields = None;
        engine.headers_initialized = true;
        engine.cursor_start = 24;
        engine.cursor_end = 25;
        engine.cursor_index = 26;
        engine.failed = false;
        engine.staged_valid = true;
        #[cfg(any(test, feature = "serde"))]
        {
            engine.serde_cache.sync(None);
        }
        engine.restore_cursor(CursorState {
            location: 7,
            folded_upto: 8,
            folded_lines: 9,
            record_index: 10,
            expected_fields: Some(11),
            headers_initialized: false,
            cursor_start: 12,
            cursor_end: 13,
            cursor_index: 14,
            failed: true,
        });
        assert_eq!(engine.location, 7);
        assert_eq!(engine.folded_upto, 8);
        assert_eq!(engine.folded_lines, 9);
        assert_eq!(engine.record_index, 10);
        assert_eq!(engine.expected_fields, Some(11));
        assert!(!engine.headers_initialized);
        assert_eq!(engine.cursor_start, 12);
        assert_eq!(engine.cursor_end, 13);
        assert_eq!(engine.cursor_index, 14);
        assert!(engine.failed);
        assert!(!engine.staged_valid);
        #[cfg(any(test, feature = "serde"))]
        assert!(!engine.serde_cache.is_ready());
    }

    #[test]
    fn window_anchors_and_release_observe_every_live_offset() {
        let mut engine = Engine::from_config_windowed(b"0123456789", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.location = 7;
        assert_eq!(engine.window_anchor(), 7);

        engine.cursor_start = 9;
        assert_eq!(engine.window_anchor(), 7);
        engine.resume = ResumeState::ignored(5, 2);
        assert_eq!(engine.window_anchor(), 2);

        #[cfg(any(test, feature = "std"))]
        {
            engine.cursor_start = NO_OFFSET;
            engine.resume = ResumeState::fresh(9);
            assert_eq!(engine.io_window_anchor(), 9);
            engine.resume.ignored = true;
            assert_eq!(engine.io_window_anchor(), 9);
        }

        engine.cursor_start = 3;
        engine.cursor_end = 8;
        engine.staged_valid = true;
        engine.release_positioned_record();
        assert_eq!(engine.cursor_start, NO_OFFSET);
        assert_eq!(engine.cursor_end, NO_OFFSET);
        assert!(!engine.staged_valid);
    }

    #[test]
    fn incremental_header_capture_preserves_offsets_and_invalidates_lookup() {
        let input = b"\xEF\xBB\xBFh1,h2\nv1,v2\n";
        let mut engine = Engine::from_config_windowed(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        engine.skip_detected_bom(input);
        engine.store_filter_column(b"stale", 9);
        assert!(
            !engine
                .headers_window(&input[..8], false)
                .expect("header ending at the edge remains incomplete")
        );
        assert!(!engine.headers_initialized);

        assert!(engine.ensure_headers_window(input).expect("wider window resolves the header"));
        assert!(engine.headers_initialized);
        assert_eq!(engine.header_record.as_ref().and_then(|record| record.get(0)), Some(&b"h1"[..]));
        let header_storage = engine.header_record.clone().expect("captured header").into_storage();
        assert_eq!(header_storage.byte_range(), 3..9);
        assert_eq!(header_storage.index(), 0);
        assert!(engine.filter_column.is_none());

        let mut unheaded = Engine::from_config_windowed(b"x\n", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        unheaded.headers_initialized = false;
        assert!(unheaded.ensure_headers_window(b"x\n").unwrap());
        assert!(unheaded.headers_initialized);
    }

    #[test]
    fn position_resets_line_origins_and_bom_detection_are_exact() {
        let mut engine = Engine::from_config_windowed(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.skip_detected_bom(b"\xEF\xBB");
        assert_eq!(engine.location, 0);
        engine.skip_detected_bom(b"\xEF\xBB\xBFa\n");
        assert_eq!(engine.location, 3);
        engine.skip_detected_bom(b"\xEF\xBB\xBFa\n");
        assert_eq!(engine.location, 3);

        {
            engine.line_base = 9;
            engine.line_origin = 8;
            engine.folded_upto = 7;
            engine.folded_lines = 6;
            engine.record_index = 5;
            engine.cursor_start = 4;
            engine.cursor_index = 3;
            engine.cursor_end = 2;
            engine.resume = ResumeState::fresh(1);
            engine.failed = true;
            engine.filter_backoff = 10;
            engine.reset_position(0, 11);
            assert_eq!(engine.location, 0);
            assert_eq!(engine.line_base, 1);
            assert_eq!(engine.line_origin, 0);
            assert_eq!(engine.folded_upto, 0);
            assert_eq!(engine.folded_lines, 0);
            assert_eq!(engine.record_index, 11);
            assert_eq!(engine.cursor_start, NO_OFFSET);
            assert_eq!(engine.cursor_index, 0);
            assert_eq!(engine.cursor_end, NO_OFFSET);
            assert_eq!(engine.resume.record_start, NO_OFFSET);
            assert!(!engine.failed);
            assert_eq!(engine.filter_backoff, 0);
        }

        #[cfg(any(test, feature = "index"))]
        {
            engine.line_origin = 3;
            engine.line_base = 9;
            engine.folded_upto = 4;
            engine.folded_lines = 5;
            engine.advance_line_origin(3, 0);
            assert_eq!(engine.line_origin, 3);
            assert_eq!(engine.line_base, 1);
            assert_eq!(engine.folded_upto, 3);
            assert_eq!(engine.folded_lines, 0);

            engine.advance_line_origin(2, 8);
            assert_eq!(engine.line_origin, 3);
            assert_eq!(engine.line_base, 1);

            engine.advance_line_origin(7, 6);
            assert_eq!(engine.line_origin, 7);
            assert_eq!(engine.line_base, 6);
            assert_eq!(engine.folded_upto, 7);
        }
    }

    #[test]
    fn skip_and_seek_replace_every_position_coordinate() {
        let mut engine = Engine::from_config_windowed(b"0123456789", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.location = 2;
        engine.record_index = 3;
        engine.cursor_start = 4;
        engine.cursor_end = 5;
        engine.resume = ResumeState::fresh(6);
        {
            engine.skip_records::<Dynamic>(7, 8);
            assert_eq!(engine.location, 9);
            assert_eq!(engine.record_index, 11);
            assert_eq!(engine.cursor_start, NO_OFFSET);
            assert_eq!(engine.cursor_end, NO_OFFSET);
            assert_eq!(engine.resume.record_start, NO_OFFSET);
        }

        engine.line_base = 20;
        engine.line_origin = 21;
        engine.folded_upto = 22;
        engine.folded_lines = 23;
        engine.cursor_start = 24;
        engine.cursor_index = 25;
        engine.cursor_end = 26;
        engine.resume = ResumeState::fresh(27);
        engine.failed = true;
        engine.filter_backoff = 28;
        engine.terminated = true;
        engine.seek_to(7, 0, 9);
        assert_eq!(engine.location, 7);
        assert_eq!(engine.line_base, 1);
        assert_eq!(engine.line_origin, 7);
        assert_eq!(engine.folded_upto, 7);
        assert_eq!(engine.folded_lines, 0);
        assert_eq!(engine.record_index, 9);
        assert_eq!(engine.cursor_start, NO_OFFSET);
        assert_eq!(engine.cursor_index, 0);
        assert_eq!(engine.cursor_end, NO_OFFSET);
        assert_eq!(engine.resume.record_start, NO_OFFSET);
        assert!(!engine.failed);
        assert_eq!(engine.filter_backoff, 0);
        assert!(!engine.terminated);
    }

    #[cfg(any(test, feature = "std"))]
    #[test]
    fn header_reset_reapplies_both_header_and_width_policies() {
        let input = b"h1,h2\nv1,v2\n";
        let mut engine = Engine::from_config(input, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(input).unwrap());
        assert!(engine.header_record.is_some());
        engine.headers_initialized = true;
        engine.expected_fields = Some(99);
        engine.field_count = FieldCount::MatchFirst;
        engine.store_filter_column(b"h1", 0);
        engine.reset_headers();
        assert!(engine.header_record.is_none());
        assert!(!engine.headers_initialized);
        assert_eq!(engine.expected_fields, None);
        assert!(engine.filter_column.is_none());

        let mut unheaded = Engine::from_config(b"a,b\n", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        unheaded.headers_initialized = true;
        unheaded.expected_fields = Some(7);
        unheaded.field_count = FieldCount::Flexible;
        unheaded.reset_headers();
        assert!(unheaded.headers_initialized);
        assert_eq!(unheaded.expected_fields, Some(7));

        let mut provided = ByteRecord::new();
        provided.push_field(b"left");
        provided.push_field(b"right");
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.headers = Headers::Provided(provided);
        settings.field_count = FieldCount::MatchFirst;
        let mut provided_engine = Engine::from_config(b"", settings);
        provided_engine.expected_fields = Some(99);
        provided_engine.reset_headers();
        assert_eq!(provided_engine.expected_fields, Some(2));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the test checks a long run of boundary cases, each with its own setup"
    )]
    fn shift_window_preserves_exact_line_cursor_and_resume_coordinates() {
        let input = b"\n\n\n\n\n\n\n\n\n\n";
        let mut unchanged = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        unchanged.line_base = 9;
        unchanged.line_origin = 3;
        unchanged.folded_upto = 11;
        unchanged.folded_lines = 4;
        unchanged.location = 5;
        unchanged.shift_window(input, 0);
        assert_eq!(unchanged.line_base, 9);
        assert_eq!(unchanged.line_origin, 3);
        assert_eq!(unchanged.folded_upto, 11);
        assert_eq!(unchanged.folded_lines, 4);
        assert_eq!(unchanged.location, 5);

        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.line_base = 10;
        engine.line_origin = 2;
        engine.folded_upto = 8;
        engine.folded_lines = 10;
        engine.location = 9;
        engine.cursor_start = 6;
        engine.cursor_end = 9;
        engine.resume = ResumeState {
            record_start: 4,
            scanned_to: 6,
            field_start: 5,
            in_quotes: true,
            ignored: false,
            retry_scan: true,
        };
        engine.shift_window(input, 4);
        assert_eq!(engine.line_base, 16);
        assert_eq!(engine.line_origin, 0);
        assert_eq!(engine.folded_upto, 4);
        assert_eq!(engine.folded_lines, 4);
        assert_eq!(engine.location, 5);
        assert_eq!(engine.cursor_start, 2);
        assert_eq!(engine.cursor_end, 5);
        assert_resume(engine.resume, 0, 2, 1, true);

        let mut before_origin = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        before_origin.line_base = 10;
        before_origin.line_origin = 4;
        before_origin.folded_upto = 8;
        before_origin.folded_lines = 5;
        before_origin.shift_window(input, 2);
        assert_eq!(before_origin.line_base, 10);
        assert_eq!(before_origin.line_origin, 2);
        assert_eq!(before_origin.folded_upto, 6);
        assert_eq!(before_origin.folded_lines, 5);
        assert_eq!(before_origin.cursor_start, NO_OFFSET);
        assert_eq!(before_origin.cursor_end, NO_OFFSET);

        let mut equal_fold = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        equal_fold.line_base = 10;
        equal_fold.line_origin = 2;
        equal_fold.folded_upto = 4;
        equal_fold.folded_lines = 7;
        equal_fold.shift_window(input, 4);
        assert_eq!(equal_fold.line_base, 17);
        assert_eq!(equal_fold.folded_upto, 0);
        assert_eq!(equal_fold.folded_lines, 0);

        let mut equal_len = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        equal_len.line_base = 10;
        equal_len.line_origin = 2;
        equal_len.folded_upto = input.len();
        equal_len.folded_lines = 10;
        equal_len.shift_window(input, 4);
        assert_eq!(equal_len.line_base, 14);
        assert_eq!(equal_len.folded_upto, 6);
        assert_eq!(equal_len.folded_lines, 6);

        let mut equal_origin = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        equal_origin.line_base = 10;
        equal_origin.line_origin = 4;
        equal_origin.folded_upto = 8;
        equal_origin.folded_lines = 8;
        equal_origin.shift_window(input, 4);
        assert_eq!(equal_origin.line_base, 14);
        assert_eq!(equal_origin.line_origin, 0);
        assert_eq!(equal_origin.folded_upto, 4);
        assert_eq!(equal_origin.folded_lines, 4);

        let mut fallback = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        fallback.line_base = 10;
        fallback.line_origin = 1;
        fallback.folded_upto = 2;
        fallback.folded_lines = 8;
        fallback.shift_window(input, 4);
        assert_eq!(fallback.line_base, 13);
        assert_eq!(fallback.line_origin, 0);
        assert_eq!(fallback.folded_upto, 0);
        assert_eq!(fallback.folded_lines, 0);
        assert_eq!(fallback.cursor_start, NO_OFFSET);
        assert_eq!(fallback.cursor_end, NO_OFFSET);

        let mut beyond_window = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        beyond_window.line_base = 10;
        beyond_window.line_origin = 1;
        beyond_window.folded_upto = input.len() + 1;
        beyond_window.folded_lines = 8;
        beyond_window.shift_window(input, 4);
        assert_eq!(beyond_window.line_base, 13);
        assert_eq!(beyond_window.folded_upto, 0);
        assert_eq!(beyond_window.folded_lines, 0);

        let mut origin_past_drop = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        origin_past_drop.line_base = 10;
        origin_past_drop.line_origin = 5;
        origin_past_drop.folded_upto = 2;
        origin_past_drop.folded_lines = 8;
        origin_past_drop.shift_window(input, 4);
        assert_eq!(origin_past_drop.line_base, 10);
        assert_eq!(origin_past_drop.line_origin, 1);
        assert_eq!(origin_past_drop.folded_upto, 1);
        assert_eq!(origin_past_drop.folded_lines, 0);
    }

    #[test]
    fn shift_resume_handles_ignored_equal_and_invalid_boundaries() {
        let mut engine = Engine::from_config_windowed(b"0123456789", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.resume = ResumeState::ignored(2, 7);
        engine.resume.field_start = 3;
        engine.shift_resume(4);
        assert_eq!(engine.resume.record_start, 0);
        assert_eq!(engine.resume.scanned_to, 3);
        assert_eq!(engine.resume.field_start, 0);
        assert!(engine.resume.ignored);

        engine.resume = ResumeState {
            record_start: 4,
            scanned_to: 6,
            field_start: 5,
            in_quotes: true,
            ignored: true,
            retry_scan: false,
        };
        engine.shift_resume(4);
        assert_eq!(engine.resume.record_start, 0);
        assert_eq!(engine.resume.scanned_to, 2);
        assert_eq!(engine.resume.field_start, 1);
        assert!(engine.resume.in_quotes);
        assert!(engine.resume.ignored);

        for resume in [
            ResumeState {
                record_start: 4,
                scanned_to: 5,
                field_start: 6,
                in_quotes: false,
                ignored: false,
                retry_scan: true,
            },
            ResumeState {
                record_start: 5,
                scanned_to: 4,
                field_start: 6,
                in_quotes: false,
                ignored: false,
                retry_scan: true,
            },
            ResumeState {
                record_start: 5,
                scanned_to: 6,
                field_start: 4,
                in_quotes: false,
                ignored: false,
                retry_scan: true,
            },
        ] {
            engine.resume = resume;
            engine.shift_resume(4);
            assert_resume(
                engine.resume,
                resume.record_start - 4,
                resume.scanned_to - 4,
                resume.field_start - 4,
                false,
            );
        }

        engine.resume = ResumeState {
            record_start: 4,
            scanned_to: 3,
            field_start: 4,
            in_quotes: true,
            ignored: false,
            retry_scan: true,
        };
        engine.shift_resume(4);
        assert_eq!(engine.resume.record_start, NO_OFFSET);
        assert_eq!(engine.resume.scanned_to, NO_OFFSET);
        assert_eq!(engine.resume.field_start, NO_OFFSET);

        engine.resume = ResumeState::new();
        engine.shift_resume(4);
        assert_eq!(engine.resume.record_start, NO_OFFSET);
    }

    #[test]
    fn owned_window_reads_release_cursors_and_preserve_exact_failures() {
        let input = b"a,b\n";
        for at_eof in [false, true] {
            let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
            engine.staged_valid = true;
            let mut output = ByteRecord::new();
            assert_eq!(
                engine.read_window_owned::<Dynamic>(input, at_eof, &mut output).unwrap(),
                Advance::Record
            );
            assert_eq!(output.get(0), Some(&b"a"[..]));
            assert_eq!(output.get(1), Some(&b"b"[..]));
            assert_eq!(engine.cursor_start, NO_OFFSET);
            assert_eq!(engine.cursor_end, NO_OFFSET);
            assert!(!engine.staged_valid);
        }

        let mut failed = Engine::from_config_windowed(b"xx", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        failed.location = 1;
        failed.failed = true;
        failed.staged_valid = true;
        failed.terminated = true;
        let mut output = ByteRecord::new();
        let error = failed
            .try_read_window_owned::<Dynamic>(b"xx", &mut output)
            .expect_err("poisoned owned read reports the exact cursor");
        assert_eq!(error.location().byte, 1);
        assert!(failed.staged_valid);
        assert!(failed.terminated);
        assert_eq!(failed.cursor_start, NO_OFFSET);
        let mut text = TextRecord::new();
        text.push_field("retained");
        let error = failed
            .try_read_window_text::<Dynamic>(b"xx", &mut text)
            .expect_err("poisoned text reads preserve their output");
        assert_eq!(error.kind(), ErrorKind::ParserFailed);
        assert_eq!(error.location().byte, 1);
        assert_eq!(text.get(0), Some("retained"));

        let mut complete = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        complete.staged_valid = true;
        assert_eq!(
            complete.try_read_window_owned::<Dynamic>(input, &mut output).unwrap(),
            Some(input.len())
        );
        assert!(complete.terminated);
        assert!(!complete.staged_valid);
        assert_eq!(complete.resume.record_start, NO_OFFSET);

        let mut resumed = Engine::from_config_windowed(b"abc", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        resumed.resume = ResumeState::fresh(0);
        resumed.resume.retry_scan = true;
        resumed.staged_valid = true;
        let mut incomplete_output = ByteRecord::new();
        assert_eq!(
            resumed.try_read_window_owned::<Dynamic>(b"abc", &mut incomplete_output).unwrap(),
            None
        );
        assert!(resumed.staged_valid);
        assert_eq!(resumed.location, 0);
        assert_eq!(resumed.resume.scanned_to, 3);

        let mut checkpointed = Engine::from_config_windowed(b"abc", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        checkpointed.resume = ResumeState::new();
        assert_eq!(
            checkpointed
                .try_read_window_owned::<Dynamic>(b"abc", &mut incomplete_output)
                .unwrap(),
            Some(3)
        );
        assert_eq!(checkpointed.resume.record_start, 0);

        let mut edge = Engine::from_config_windowed(b"\"a\"\r", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert_eq!(
            edge.read_window_owned::<Dynamic>(b"\"a\"\r", false, &mut incomplete_output)
                .unwrap(),
            Advance::NeedMore
        );
        assert_eq!(edge.location, 0);
    }

    #[test]
    fn header_windows_distinguish_complete_truncated_and_settled_errors() {
        let complete = b"h1,h2\nv1,v2\n";
        let mut initialized = Engine::from_config_windowed(complete, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        initialized.headers_initialized = true;
        initialized.location = 7;
        initialized.record_index = 9;
        assert!(initialized.headers_window(complete, false).unwrap());
        assert_eq!(initialized.location, 7);
        assert_eq!(initialized.record_index, 9);

        let mut eof_header = Engine::from_config_windowed(b"header", ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        assert!(eof_header.headers_window(b"header", true).unwrap());
        assert!(eof_header.headers_initialized);

        let mut truncated = Engine::from_config_windowed(b"\"a\"\r", ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        truncated.location = 0;
        truncated.record_index = 0;
        assert!(!truncated.headers_window(b"\"a\"\r", false).unwrap());
        assert_eq!(truncated.location, 0);
        assert_eq!(truncated.record_index, 0);
        assert!(!truncated.headers_initialized);

        let mut settled = Engine::from_config_windowed(b"a\"x", ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        let error = settled
            .headers_window(b"a\"x", false)
            .expect_err("interior malformed byte is settled");
        assert_eq!(error.location().byte, 1);
    }

    #[test]
    fn terminator_detection_checks_the_exact_lead_and_tail_range() {
        let mut settings = ParserSettings::unheaded(
            Dialect {
                record_ending: RecordEnding::Byte(b' '),
                ..Dialect::CSV
            },
            Limits::DEFAULT,
        );
        settings.skip_initial_space = true;
        let mut whitespace = Engine::from_config_windowed(b"a ", settings);
        whitespace.location = 2;
        assert!(!whitespace.ended_on_terminator::<Dynamic>(b"a "));
        let mut engine = Engine::from_config_windowed(b"a\n", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert!(!engine.ended_on_terminator::<Dynamic>(b"a\n"));
        engine.location = 2;
        assert!(engine.ended_on_terminator::<Dynamic>(b"a\n"));
        assert!(!engine.ended_on_terminator::<Dynamic>(b"ax"));

        #[cfg(any(test, feature = "multibyte"))]
        {
            let mut dialect = Dialect::CSV;
            dialect.ending_tail = crate::config::Tail::of(b"\nXY");
            let mut engine = Engine::from_config_windowed(b"aa\nXY", ParserSettings::unheaded(dialect, Limits::DEFAULT));
            engine.location = 5;
            assert!(engine.ended_on_terminator::<Dynamic>(b"aa\nXY"));
            assert!(!engine.ended_on_terminator::<Dynamic>(b"aa\nXZ"));
            engine.location = 2;
            assert!(!engine.ended_on_terminator::<Dynamic>(b"aa\nXY"));
        }
    }

    #[test]
    fn settled_window_errors_are_not_misclassified_as_truncation() {
        let malformed = b"a\"x";
        let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);

        let mut chunk = Engine::from_config_windowed(malformed, settings.clone());
        chunk.advance_window::<Dynamic>(malformed, false).unwrap_err();

        let mut owned = Engine::from_config_windowed(malformed, settings);
        let mut output = ByteRecord::new();
        owned.read_window_owned::<Dynamic>(malformed, false, &mut output).unwrap_err();
    }

    #[test]
    fn separator_lookahead_uses_the_widest_separator() {
        let engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert_eq!(engine.separator_lookahead(), 1);

        #[cfg(any(test, feature = "multibyte"))]
        {
            let mut dialect = Dialect::CSV;
            dialect.delimiter_tail = crate::config::Tail::of(b"::::");
            dialect.ending_tail = crate::config::Tail::of(b"...");
            let engine = Engine::from_config(b"", ParserSettings::unheaded(dialect, Limits::DEFAULT));
            assert_eq!(engine.separator_lookahead(), 4);

            dialect.delimiter_tail = crate::config::Tail::of(b"::");
            dialect.ending_tail = crate::config::Tail::of(b"....");
            let engine = Engine::from_config(b"", ParserSettings::unheaded(dialect, Limits::DEFAULT));
            assert_eq!(engine.separator_lookahead(), 4);
        }
    }
}
