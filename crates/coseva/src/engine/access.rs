// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Materializing the current record into the caller's chosen shape.

#[cfg(test)]
use core::cell::Cell;
#[cfg(target_arch = "x86_64")]
use core::marker::PhantomData;
#[cfg(any(test, feature = "parallel"))]
use core::ops::ControlFlow;
use core::ops::Range;
use core::{mem, ptr};

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use coseva_unsafe::record::PlainDecline;
use coseva_unsafe::storage::{RecordStorage, Utf8RecordError};
#[cfg(any(test, feature = "serde"))]
use serde::Deserialize;

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use super::borrowed_parser;
use super::headers::TypedMapping;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use super::record_parser::{try_parse_default_borrowed_plain_cached, try_parse_default_borrowed_quoted};
use super::{Engine, FieldAliases, NO_OFFSET, not_positioned, physical_line};
use crate::byte_record::ByteRecord;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::config::Escape;
use crate::config::Nulls;
use crate::encoding::{CsvDecode, CsvDecodeOwned, DecodeNew, DecodeSink, MappedRecord};
use crate::error::{Error, ErrorKind, Location};
use crate::format::CsvFormat;
use crate::reclaim::should_reclaim;
use crate::record::Record;
use crate::search::Literal;
#[cfg(any(test, feature = "serde"))]
use crate::serde::deserialize_full_record;
use crate::text_record::TextRecord;
#[cfg(test)]
mod remediation_tests;

#[cfg(test)]
std::thread_local! {
    static BATCHED_MYSQL_MARKINGS: Cell<usize> = const {
        Cell::new(0)
    };
}

impl Engine {
    #[cfg(test)]
    pub(crate) fn scratch_capacity_for_testing(&self) -> usize {
        self.spans.scratch_capacity()
    }

    #[cfg(test)]
    pub(crate) fn span_capacity_for_testing(&self) -> usize {
        self.spans.capacity()
    }

    #[inline]
    fn clear_staged_selection(&mut self) {
        let _ = mem::take(&mut self.staged_form_owned);
        let _ = mem::take(&mut self.staged_valid);
    }

    #[inline]
    fn distinguishes_nulls(&self) -> bool {
        self.nulls != Nulls::None
    }

    #[inline]
    pub(super) fn record_error_location(input: &[u8], line_base: u64, line_origin: usize, start: usize, record: u64) -> Location {
        Location {
            byte: start,
            line: physical_line(input, line_base, line_origin, start),
            record,
            field: 0,
        }
    }

    #[inline]
    pub(super) fn cached_identity_matches(
        cached_names: &'static [&'static str],
        cached_aliases: FieldAliases,
        names: &'static [&'static str],
        aliases: FieldAliases,
    ) -> bool {
        ptr::eq(cached_names.as_ptr(), names.as_ptr())
            && cached_names.len() == names.len()
            && cached_aliases.len() == aliases.len()
            && (aliases.is_empty() || ptr::eq(cached_aliases.as_ptr(), aliases.as_ptr()))
    }

    #[inline]
    fn should_reclaim_engine_buffer(capacity: usize, live: usize) -> bool {
        should_reclaim(capacity, live)
    }

    #[inline]
    pub(super) fn fold_plain_record_terminator(&mut self, record_start: usize, terminated: bool, terminator: u8) {
        if terminator == b'\n' {
            self.fold_record_lines(record_start, u64::from(terminated));
        }
    }

    #[inline]
    pub(super) fn fold_record_lines(&mut self, record_start: usize, newlines: u64) {
        if self.folded_upto != record_start {
            return;
        }
        self.folded_lines += newlines;
        self.folded_upto = self.location;
    }

    /// Fold a plain record's newlines into the running count.
    ///
    /// The plain kernel only accepts records without quotes, so when the
    /// terminator is a line feed the record can hold no other, and the whole
    /// count is whether it ended on one. Folding is skipped unless the record
    /// begins exactly where the last fold ended, which keeps the count honest
    /// across a record that is parsed twice, a comment run that is stepped
    /// over, and any path that reaches the location by other means: the tally
    /// then simply stops describing the drop and the scan takes over.
    #[inline]
    pub(super) fn fold_plain_record<F: CsvFormat>(&mut self, record_start: usize, terminated: bool) {
        self.fold_plain_record_terminator(record_start, terminated, self.fmt_terminator::<F>());
    }

    #[inline]
    fn check_materialized(&mut self) -> Option<(Range<usize>, u64)> {
        if self.cursor_start == NO_OFFSET {
            not_positioned();
        }
        // If the record is already materialized, reuse its saved extent.
        if self.cursor_end != NO_OFFSET && !self.staged_valid {
            return Some((self.cursor_start..self.cursor_end, self.cursor_index));
        }

        // This reader wants spans, so future window records should stage
        // spans too.
        self.clear_staged_selection();
        None
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates out-of-line framing and parse_record dispatch on steady-state SliceReader reads"
    )]
    fn try_materialize_batched_delim<F: CsvFormat, const DELIMITER: u8>(&mut self, input: &[u8]) -> Option<(Range<usize>, u64)> {
        let record_start = self.cursor_start;
        if !self.try_begin_spans(input) {
            return None;
        }
        let plain_declined_on_quote = if self.borrowed_quotes == 0
            && input.len().saturating_sub(record_start) >= borrowed_parser::DEFAULT_BORROWED_PROBE
        {
            match try_parse_default_borrowed_plain_cached::<DELIMITER>(input, record_start, &mut self.spans, &mut self.plain_mask_cache) {
                Ok(consumed) => {
                    let end = record_start + consumed;
                    let index = self.cursor_index;
                    self.cursor_end = end;
                    self.staged_valid = false;
                    self.staged_form_owned = false;
                    self.location = end;
                    self.record_index = index + 1;
                    if end == input.len() {
                        self.note_terminated();
                    }
                    self.fold_plain_record_terminator(record_start, true, b'\n');
                    let nulls = self.fmt_nulls::<F>();
                    #[cfg(target_arch = "x86_64")]
                    if !matches!(nulls, Nulls::None)
                        && (!matches!(nulls, Nulls::Mysql) || !self.plain_mask_cache.certified_no_byte(input, record_start, end, b'\\'))
                    {
                        #[cfg(test)]
                        if matches!(nulls, Nulls::Mysql) {
                            BATCHED_MYSQL_MARKINGS.with(|count| count.set(count.get() + 1));
                        }
                        self.mark_null_spans_cold(input, nulls);
                    }
                    // Only the AVX2 cache refills certify watched-byte absence.
                    #[cfg(not(target_arch = "x86_64"))]
                    if
                    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "the only added case is Nulls::None, whose marking match arm performs no reads, writes, allocation, or error handling")]
                    !matches!(nulls, Nulls::None) {
                        #[cfg(test)]
                        if matches!(nulls, Nulls::Mysql) {
                            BATCHED_MYSQL_MARKINGS.with(|count| count.set(count.get() + 1));
                        }
                        self.mark_null_spans_cold(input, nulls);
                    }
                    return Some((record_start..end, index));
                }
                Err(reason) => reason == PlainDecline::Quote,
            }
        } else {
            self.borrowed_quotes != 0
        };

        if plain_declined_on_quote
            && self.dialect.escape == Escape::DoubleQuote
            && let Some((consumed, quoted, lines)) =
                try_parse_default_borrowed_quoted::<DELIMITER>(input, record_start, &mut self.spans, self.windowed)
        {
            let end = record_start + consumed;
            let index = self.cursor_index;
            self.cursor_end = end;
            self.staged_valid = false;
            self.staged_form_owned = false;
            self.location = end;
            self.record_index = index + 1;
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
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "The added None-policy call returns without reading spans, modifying state, allocating, or scanning")]
            if !matches!(nulls, Nulls::None) {
                self.mark_null_spans_cold(input, nulls);
            }
            return Some((record_start..end, index));
        }
        None
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format delimiter into steady-state SliceReader materialization"
    )]
    fn try_materialize_fast<F: CsvFormat>(&mut self, input: &[u8]) -> Option<(Range<usize>, u64)> {
        if self.cursor_end != NO_OFFSET
            || self.failed
            || (self.owned_parser.is_none() && !self.borrowed_fast_nulls)
            || !self.fmt_plain_kernel::<F>()
            || self.location != self.cursor_start
        {
            return None;
        }
        match self.plain_delimiter::<F>() {
            Some(b',') => self.try_materialize_batched_delim::<F, b','>(input),
            Some(b'\t') => self.try_materialize_batched_delim::<F, b'\t'>(input),
            Some(b';') => self.try_materialize_batched_delim::<F, b';'>(input),
            Some(b'|') => self.try_materialize_batched_delim::<F, b'|'>(input),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn materialize_full_slow<F: CsvFormat>(&mut self, input: &[u8]) -> Result<(Range<usize>, u64), Error> {
        self.rewind_to_current();
        let (range, index) = self.parse_positioned_record::<F>(input, false)?;
        self.cursor_end = range.end;
        Ok((range, index))
    }

    #[cold]
    #[inline(never)]
    fn parser_failed(&self, input: &[u8]) -> Error {
        self.error(input, ErrorKind::ParserFailed, self.location)
    }

    /// Ensure the current record is parsed with every field materialized.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keeps steady-state borrowed/typed materialization inline while outlining cold fallback"
    )]
    pub(super) fn materialize_full<F: CsvFormat>(&mut self, input: &[u8]) -> Result<(Range<usize>, u64), Error> {
        if self.failed {
            return Err(self.parser_failed(input));
        }
        if let Some(res) = self.check_materialized() {
            return Ok(res);
        }
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        ))]
        if let Some(res) = self.try_materialize_fast::<F>(input) {
            return Ok(res);
        }
        self.materialize_full_slow::<F>(input)
    }

    /// Borrow the current record.
    ///
    /// # Panics
    ///
    /// Panics if [`Self::advance`] has not reported a record.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "borrowed record construction must scalarize the validated span view"
    )]
    pub(crate) fn record<'a, F: CsvFormat>(&'a mut self, input: &'a [u8]) -> Result<Record<'a>, Error> {
        let (range, index) = self.materialize_full::<F>(input)?;
        Ok(Record::new(self.spans.resolved(input), range, index).with_null_aware(self.distinguishes_nulls()))
    }

    /// Advance the parser toward the next occurrence of `literal`.
    ///
    /// Returns the hit offset, or the end of input if none remains. The parser
    /// only repositions when the skipped span has no quotes, so record
    /// terminators stay unambiguous; the boolean reports whether anything was
    /// actually skipped.
    pub(super) fn seek_candidate(&mut self, input: &[u8], literal: &Literal) -> (usize, bool) {
        let from = self.location;
        let quote = self.dialect.quote;
        let terminator = self.dialect.record_ending.byte();

        // A quote in the skipped span makes terminator counting unreliable,
        // so the caller walks the intervening records instead.
        let (rel_hit, scan) = literal.seek_and_scan_skip(&input[from..], quote, terminator);
        let hit = from + rel_hit;
        let Some(crate::search::SkipSpanSummary::Terminators {
            count: records,
            last_offset: at,
        }) = scan
        else {
            return (hit, false);
        };
        let skipped = &input[from..hit];

        if !self.skipped_prefix_fits_limits(&skipped[..=at]) {
            return (hit, false);
        }
        // gamma::skip(assign_value.default, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(arith.add_to_sub, reason = "mutation causes non-termination or unbounded resource use")
        self.location = from + at + 1;
        self.record_index += records.get() as u64;

        (hit, true)
    }

    /// Satisfy a byte-record read from already-staged or already-materialized
    /// parser state.
    ///
    /// Returns `false` when staged data cannot satisfy the request without
    /// parsing the positioned record.
    #[inline]
    fn try_take_staged_byte_record(&mut self, input: &[u8], output: &mut ByteRecord) -> bool {
        if self.cursor_start == NO_OFFSET {
            not_positioned();
        }

        if self.cursor_end != NO_OFFSET {
            if self.staged_valid
                && let Some(staged) = self.staged_record.as_deref_mut()
            {
                let _ = mem::take(&mut self.staged_valid);
                mem::swap(output, staged);
                self.cursor_end = NO_OFFSET;
                return true;
            }

            self.staged_form_owned = true;
            let record = Record::new(self.spans.resolved(input), self.cursor_start..self.cursor_end, self.cursor_index)
                .with_null_aware(self.distinguishes_nulls());
            output.replace_from(&record);
            return true;
        }
        false
    }

    /// Fill reusable owned byte storage with the current positioned record.
    ///
    /// When eligible, this parses directly into `output` without copying
    /// through the staging buffer.
    ///
    /// # Panics
    ///
    /// Panics if [`Self::advance`] has not reported a record.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "eliminates per-record call overhead on steady-state SliceReader::read_byte_record_into"
    )]
    pub(crate) fn read_byte_record_into<F: CsvFormat>(&mut self, input: &[u8], output: &mut ByteRecord) -> Result<(), Error> {
        #[cfg(target_arch = "x86_64")]
        if self.can_read_positioned_owned_fast::<F>(output.storage())
            && self.try_read_positioned_owned_fast::<F>(input, output.storage_mut())
        {
            return Ok(());
        }
        self.read_byte_record_into_slow::<F>(input, output)
    }

    #[inline(never)]
    fn read_byte_record_into_slow<F: CsvFormat>(&mut self, input: &[u8], output: &mut ByteRecord) -> Result<(), Error> {
        // Other paths check positioning in try_take_staged_byte_record or
        // rewind_to_current; the x86 fast path can access offsets first.
        #[cfg(target_arch = "x86_64")]
        if self.cursor_start == NO_OFFSET {
            not_positioned();
        }
        if self.cursor_end != NO_OFFSET {
            let _ = self.try_take_staged_byte_record(input, output);
            return Ok(());
        }
        #[cfg(target_arch = "x86_64")]
        if self.general_plain_fast && !self.failed && self.borrowed_quotes == 0 && !output.storage().is_unallocated() {
            if self.location != self.cursor_start {
                self.location = self.cursor_start;
                self.record_index = self.cursor_index;
            }
            if self.try_read_general_plain::<F, false>(input, output.storage_mut(), false) {
                return Ok(());
            }
        }
        self.read_owned::<F>(input, output)
    }

    /// Parse the positioned record straight into `output`.
    ///
    /// Keeping this wrapper as the only call site preserves inlining of the
    /// large parse body; a second caller measurably slows every reader.
    #[inline]
    pub(super) fn read_owned<F: CsvFormat>(&mut self, input: &[u8], output: &mut ByteRecord) -> Result<(), Error> {
        self.rewind_to_current();
        self.read_owned_positioned::<F>(input, output)
    }

    #[inline]
    pub(super) fn read_owned_positioned<F: CsvFormat>(&mut self, input: &[u8], output: &mut ByteRecord) -> Result<(), Error> {
        if !self.read_physical_storage::<F>(input, output.storage_mut(), false)? {
            not_positioned();
        }
        Ok(())
    }

    #[cfg(any(test, feature = "parallel"))]
    #[inline]
    pub(crate) fn read_next_byte_record_into<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut ByteRecord,
    ) -> Result<ControlFlow<()>, Error> {
        // Chunk readers only perform owned physical reads, which never
        // publish borrowed staging.
        if self.headers_initialized && self.cursor_start == NO_OFFSET {
            return Ok(if self.read_physical_storage::<F>(input, output.storage_mut(), false)? {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            });
        }
        if !self.advance::<F>(input)? {
            return Ok(ControlFlow::Break(()));
        }
        self.read_byte_record_into::<F>(input, output)?;
        Ok(ControlFlow::Continue(()))
    }

    /// Read the current record into reusable validated UTF-8 storage.
    ///
    /// The record lends its own buffers to the byte-record parse, so the
    /// fields are laid down once and then validated where they lie. Nothing
    /// is copied between an intermediate byte record and the text record.
    ///
    /// # Panics
    ///
    /// Panics if [`Self::advance`] has not reported a record.
    ///
    /// # Errors
    ///
    /// Returns a parse error or the first invalid UTF-8 field.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the transactional refill closure must disappear from the owned-record hot path"
    )]
    pub(crate) fn read_text_record_into<F: CsvFormat>(&mut self, input: &[u8], output: &mut TextRecord) -> Result<(), Error> {
        #[cfg(target_arch = "x86_64")]
        if self.can_read_positioned_owned_fast::<F>(output.storage())
            && let Some(commit) =
                output.try_refill_checked_with((&mut *self, input), super::cursor::PositionedOwnedFastTextRefill::<F>(PhantomData))
        {
            self.commit_positioned_owned_fast(input, commit);
            return Ok(());
        }
        self.read_text_record_tracking::<F>(input, output).map_err(|(error, _)| error)
    }

    #[inline]
    pub(super) fn read_text_record_tracking<F: CsvFormat>(&mut self, input: &[u8], output: &mut TextRecord) -> Result<(), (Error, bool)> {
        let line_base = self.line_base;
        let line_origin = self.line_origin;
        match output.refill_replaced(|storage| self.read_text_storage::<F>(input, storage)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err((error, false)),
            Err((Utf8RecordError::InvalidField { index, error }, byte_range, record_index, fields)) => {
                let start = byte_range.start;
                // A later field, closing quote, or trimmed ASCII byte can
                // already separate this sequence from any future bytes.
                let can_extend = error.error_len().is_none()
                    && index + 1 == fields
                    && byte_range.end.checked_sub(1).is_some_and(|last| !input[last].is_ascii());
                Err((
                    Error::utf8(error, index, Location::UNKNOWN).at(Self::record_error_location(
                        input,
                        line_base,
                        line_origin,
                        start,
                        record_index,
                    )),
                    can_extend,
                ))
            }
        }
    }

    #[inline]
    fn try_take_staged_text_storage(&mut self, input: &[u8], output: &mut RecordStorage) -> bool {
        if self.cursor_start == NO_OFFSET {
            not_positioned();
        }

        if self.cursor_end != NO_OFFSET {
            if self.staged_valid
                && let Some(staged) = self.staged_record.as_deref_mut()
            {
                let _ = mem::take(&mut self.staged_valid);
                mem::swap(output, staged.storage_mut());
                self.cursor_end = NO_OFFSET;
                return true;
            }

            self.staged_form_owned = true;
            let record = Record::new(self.spans.resolved(input), self.cursor_start..self.cursor_end, self.cursor_index)
                .with_null_aware(self.distinguishes_nulls());
            record.spans.copy_into_storage(output, record.byte_range().len());
            output.set_null_aware(record.null_aware);
            output.set_location(record.byte_range(), record.index());
            return true;
        }
        false
    }

    fn read_text_storage<F: CsvFormat>(&mut self, input: &[u8], output: &mut RecordStorage) -> Result<(), Error> {
        if self.try_take_staged_text_storage(input, output) {
            return Ok(());
        }

        self.rewind_to_current();
        if !self.read_physical_text_storage::<F>(input, output)? {
            not_positioned();
        }
        Ok(())
    }

    /// Decode the current record, permitting fields borrowed from parser
    /// storage.
    ///
    /// The caller must have positioned the engine on a record before calling
    /// this method.
    ///
    /// # Errors
    ///
    /// Returns a parse or typed conversion error.
    pub(crate) fn decoded<'record, T, F: CsvFormat>(&'record mut self, input: &'record [u8]) -> Result<T, Error>
    where
        T: CsvDecode<'record>,
    {
        self.prepare_line_mapping(input, T::field_names(), T::field_aliases())?;
        self.decode_resolved::<_, F>(input, None, DecodeNew::<T>::new())
    }

    /// Decode the current record into a caller-owned value, reusing its
    /// allocations.
    ///
    /// The caller must have positioned the engine on a record before calling
    /// this method. Derived [`CsvDecode`] implementations decode heap-bearing
    /// fields in place, so reusing one `output` avoids per-record allocations.
    ///
    /// # Errors
    ///
    /// Returns a parse or typed conversion error. `output` stays valid but may
    /// be partially updated.
    pub(crate) fn decode_into<T, F: CsvFormat>(&mut self, input: &[u8], output: &mut T) -> Result<(), Error>
    where
        T: CsvDecodeOwned,
    {
        self.prepare_line_mapping(input, T::field_names(), T::field_aliases())?;
        self.decode_resolved::<_, F>(input, None, output)
    }

    #[inline]
    fn prepare_decode_with_mapping(&self, input: &[u8]) -> Result<(), Error> {
        if self.failed {
            return Err(self.error(input, ErrorKind::ParserFailed, self.location));
        }
        Ok(())
    }

    /// Decode an iterator row through its run-wide mapping.
    pub(crate) fn decode_with_mapping<'record, S, F: CsvFormat>(
        &'record mut self,
        input: &'record [u8],
        mapping: &TypedMapping,
        sink: S,
    ) -> Result<S::Output, Error>
    where
        S: DecodeSink<'record>,
    {
        self.decode_resolved::<_, F>(input, Some(mapping), sink)
    }

    fn decode_resolved<'record, S, F: CsvFormat>(
        &'record mut self,
        input: &'record [u8],
        iterator_mapping: Option<&TypedMapping>,
        sink: S,
    ) -> Result<S::Output, Error>
    where
        S: DecodeSink<'record>,
    {
        // A poisoned parser reports the poisoning rather than the original
        // fault, matching every other second view of a failed line. Reparsing
        // would otherwise reproduce the underlying error and hide the fact that
        // the parser is no longer usable. `parse_positioned_record` does not
        // check this itself, so the guard belongs here.
        self.prepare_decode_with_mapping(input)?;

        let line_base = self.line_base;
        let line_origin = self.line_origin;
        // Full vectorized materialization populates the borrowed record once
        // and avoids reparsing records already located by streaming front ends.
        // Only the fields selected by `mapping` are converted into the target.
        //
        // Routed through `materialize_full` rather than parsing directly so a
        // record the caller has already viewed is not parsed a second time.
        // `materialize_full` rewinds itself only when it must reparse, so it
        // must not be handed a position dragged back to the record start.
        let (range, record_index) = self.materialize_full::<F>(input)?;
        // Resolve before parsing for error precedence, then borrow the cache
        // after materialization so a line does not clone the shared indices.
        let mapping = iterator_mapping.unwrap_or_else(|| self.typed_mapping.as_ref().map_or(&TypedMapping::Identity, |entry| &entry.2));
        let start = range.start;
        let spans = self.spans.resolved(input);
        let null_aware = self.distinguishes_nulls();
        let record = Record::new(spans, range, record_index).with_null_aware(null_aware);
        let result = match mapping {
            TypedMapping::Identity => S::ABSORB_IDENTITY(sink, &record),
            TypedMapping::Mapped(mapping) => sink.absorb(&MappedRecord::new(&record, mapping)),
        };
        result.map_err(|error| error.at(Self::record_error_location(input, line_base, line_origin, start, record_index)))
    }

    /// Current byte offset.
    #[must_use]
    pub(crate) const fn byte_offset(&self) -> usize {
        self.location
    }

    /// Account for bytes skipped without a record fold before losing access
    /// to a caller-owned window. Drop must not call the caller's `AsRef`.
    pub(crate) fn finish_line_fold(&mut self, input: &[u8]) {
        if self.folded_upto < self.location {
            self.folded_lines = physical_line(input, self.folded_lines, self.folded_upto, self.location);
            self.folded_upto = self.location;
        }
    }

    /// Current parser location without reading from an external input buffer.
    #[must_use]
    pub(crate) const fn folded_location(&self) -> Location {
        Location {
            byte: self.location,
            line: self.line_base.saturating_add(self.folded_lines),
            record: self.record_index,
            field: 0,
        }
    }

    /// Current parser location.
    #[must_use]
    pub(crate) fn location(&self, input: &[u8]) -> Location {
        if self.folded_upto == self.location {
            return self.folded_location();
        }
        let line = if self.folded_upto < self.location {
            physical_line(
                input,
                self.line_base.saturating_add(self.folded_lines),
                self.folded_upto,
                self.location,
            )
        } else {
            physical_line(input, self.line_base, self.line_origin, self.location)
        };
        Location {
            line,
            ..self.folded_location()
        }
    }

    #[cfg(all(test, any(test, feature = "index")))]
    pub(crate) fn line_for_offset(&self, input: &[u8], byte: usize) -> u64 {
        physical_line(input, self.line_base, self.line_origin, byte)
    }

    /// Step past the current record, returning its start and the physical
    /// line it starts on.
    ///
    /// The line comes from the line feeds folded over the records parsed since
    /// the line origin when they reach this record, and from a count since the
    /// origin otherwise. Either way the origin then moves onto the record, so
    /// the next lookup starts from here. The record itself is framed when
    /// [`Self::frame_plain_record`] can, and parsed in full otherwise, so every
    /// error is the one a view of the record would report.
    ///
    /// # Errors
    ///
    /// Returns a positioned error for malformed input or exceeded limits.
    #[cfg(any(test, feature = "index"))]
    pub(crate) fn locate_record<F: CsvFormat>(&mut self, input: &[u8]) -> Result<(usize, u64), Error> {
        let start = self.cursor_start;
        if start == NO_OFFSET {
            not_positioned();
        }
        let line = if self.folded_upto == start {
            self.line_base.saturating_add(self.folded_lines)
        } else {
            physical_line(input, self.line_base, self.line_origin, start)
        };
        self.advance_line_origin(start, line);
        if !self.frame_plain_record::<F>(input)? {
            self.materialize_full::<F>(input)?;
        }
        Ok((start, line))
    }

    /// Whether parsing has reached EOF or stopped after an error.
    #[must_use]
    pub(crate) const fn is_done(&self, input: &[u8]) -> bool {
        self.failed || self.location >= input.len()
    }

    /// Whether parsing stopped after an error.
    #[must_use]
    pub(crate) const fn has_failed(&self) -> bool {
        self.failed
    }

    /// Hand back scratch capacity grown by an unusually large record.
    ///
    /// Called only from the streaming front ends, on the same already-copying
    /// path that reclaims their window, so a run of ordinary records never
    /// pays for it.
    pub(crate) fn reclaim_scratch(&mut self) {
        let live = self.spans.scratch_len();
        if Self::should_reclaim_engine_buffer(self.spans.scratch_capacity(), live) {
            self.spans.shrink_scratch_to(live.max(8 * 1024));
        }
        let fields = self.spans.len();
        if Self::should_reclaim_engine_buffer(self.spans.capacity(), fields) {
            self.spans.shrink_to(fields.max(8 * 1024));
        }
    }

    /// Deserialize the current record into `T`, allowing borrows from parser
    /// storage.
    ///
    /// The caller must have positioned the engine on a record before calling
    /// this method. Borrowed `&str`/`[u8]` fields point into the owned scratch
    /// buffer and are invalidated by the next mutable parser call. Header
    /// mapping applies with [`crate::config::Headers::FirstRecord`] and [`crate::config::Headers::Provided`].
    ///
    /// # Errors
    ///
    /// Returns deserialization, I/O, or parse errors.
    #[cfg(any(test, feature = "serde"))]
    #[cfg(test)]
    pub(crate) fn deserialized<'record, T, F: CsvFormat>(&'record mut self, input: &'record [u8]) -> Result<T, Error>
    where
        T: Deserialize<'record>,
    {
        self.deserialized_line::<T, F>(input, None)
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn deserialized_line<'record, T, F: CsvFormat>(
        &'record mut self,
        input: &'record [u8],
        mut frontend_failed: Option<&mut bool>,
    ) -> Result<T, Error>
    where
        T: Deserialize<'record>,
    {
        let mut mark_failed = |error| {
            if let Some(failed) = frontend_failed.as_deref_mut() {
                *failed = true;
            }
            error
        };
        if self.failed {
            return Err(mark_failed(self.error(input, ErrorKind::ParserFailed, self.location)));
        }
        if !self.serde_cache.is_ready() {
            self.ensure_headers_synced(input).map_err(&mut mark_failed)?;
        }

        // Full vectorized materialization populates the borrowed record once
        // before Serde converts the requested fields.
        //
        // `materialize_full` reuses a record a front end already parsed and
        // rewinds only when it has to reparse. It must not be handed a position
        // dragged back to the record start, or it returns the saved extent
        // while leaving the parser pointing at a record it has already emitted.
        let line_base = self.line_base;
        let line_origin = self.line_origin;
        let (range, record_index) = self.materialize_full::<F>(input).map_err(mark_failed)?;
        let start = range.start;
        let record = Record::new(self.spans.resolved(input), range, record_index).with_null_aware(self.distinguishes_nulls());

        let cache = if self.header_record.is_some() {
            self.serde_cache.ready()
        } else {
            None
        };
        deserialize_full_record(&record, cache).map_err(|error| {
            let location = Self::record_error_location(input, line_base, line_origin, start, record_index);
            error.at(location)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::*;
    use crate::config::{Dialect, FormatTag, Limits, ParserSettings, RecordEnding};
    use crate::encoding::{DecodeRecord, FusedFields};
    use crate::format::Dynamic;
    use crate::span::SpanStorage;
    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn deserialized_lines_mark_frontend_failures_without_reparsing_a_poisoned_engine() {
        let input = b"first,second\nfirst,second\n";
        for track_frontend in [false, true] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
            for _ in 0..2 {
                assert!(engine.advance::<Dynamic>(input).unwrap());
                let value: Vec<String> = engine.deserialized_line::<_, Dynamic>(input, None).expect("valid sequence");
                assert_eq!(value, ["first", "second"]);
            }
            engine.failed = true;
            let mut failed = false;
            let frontend = track_frontend.then_some(&mut failed);
            let before = engine.location;
            let error = engine
                .deserialized_line::<Vec<String>, Dynamic>(input, frontend)
                .expect_err("a poisoned engine is not parsed again");
            assert_eq!(error.kind(), ErrorKind::ParserFailed);
            assert_eq!(error.location().byte, before);
            assert_eq!(engine.location, before);
            assert_eq!(failed, track_frontend);
        }

        let malformed = b"\"unterminated";
        let mut engine = Engine::from_config(malformed, ParserSettings::headed(Dialect::CSV, Limits::DEFAULT));
        let mut failed = false;
        let error = engine
            .deserialized_line::<Vec<String>, Dynamic>(malformed, Some(&mut failed))
            .expect_err("header initialization propagates its failure");
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert!(failed);

        let invalid = b"\xFF\n";
        let mut engine = Engine::from_config(invalid, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(invalid).unwrap());
        let error = engine
            .deserialized_line::<Vec<String>, Dynamic>(invalid, None)
            .expect_err("string conversion rejects invalid UTF-8");
        assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)));
        assert_eq!(error.location().byte, 0);
        assert!(!engine.failed);
    }

    #[cfg(any(test, feature = "index"))]
    #[test]
    #[should_panic(expected = "no current record")]
    fn locate_record_requires_a_positioned_record() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let _ = engine.locate_record::<Dynamic>(input);
    }

    #[test]
    #[should_panic(expected = "no current record")]
    fn test_materialize_full_unpositioned() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let _ = engine.materialize_full::<Dynamic>(input);
    }

    #[test]
    #[should_panic(expected = "no current record")]
    fn test_read_byte_record_unpositioned() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut out = ByteRecord::new();
        let _ = engine.read_byte_record_into::<Dynamic>(input, &mut out);
    }

    #[test]
    #[should_panic(expected = "no current record")]
    fn test_read_text_record_unpositioned() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut out = TextRecord::new();
        let _ = engine.read_text_record_into::<Dynamic>(input, &mut out);
    }

    #[derive(Debug, PartialEq, Eq)]
    struct TestRow {
        col1: String,
        col2: String,
    }

    impl<'record> crate::encoding::CsvDecode<'record> for TestRow {
        fn csv_decode<R>(record: &R) -> Result<Self, crate::error::Error>
        where
            R: crate::encoding::DecodeRecord<'record> + ?Sized,
        {
            let col1 = String::from_utf8_lossy(record.get_field(0).unwrap_or_default()).into_owned();
            let col2 = String::from_utf8_lossy(record.get_field(1).unwrap_or_default()).into_owned();
            Ok(Self { col1, col2 })
        }

        fn field_names() -> &'static [&'static str] {
            &["col1", "col2"]
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct FusedTestRow {
        col1: String,
        col2: String,
    }

    impl<'record> crate::encoding::CsvDecode<'record> for FusedTestRow {
        const FUSED_ARITY: Option<usize> = Some(2);

        fn csv_decode<R>(record: &R) -> Result<Self, crate::error::Error>
        where
            R: crate::encoding::DecodeRecord<'record> + ?Sized,
        {
            let col1 = String::from_utf8_lossy(record.get_field(0).unwrap_or_default()).into_owned();
            let col2 = String::from_utf8_lossy(record.get_field(1).unwrap_or_default()).into_owned();
            Ok(Self { col1, col2 })
        }

        fn fused_decode(fields: &crate::encoding::FusedFields<'record>) -> Result<Self, crate::error::Error> {
            let col1 = String::from_utf8_lossy(fields.get_field(0).unwrap_or_default()).into_owned();
            let col2 = String::from_utf8_lossy(fields.get_field(1).unwrap_or_default()).into_owned();
            Ok(Self { col1, col2 })
        }

        fn fused_decode_into(&mut self, fields: &crate::encoding::FusedFields<'record>) -> Result<(), crate::error::Error> {
            self.col1 = String::from_utf8_lossy(fields.get_field(0).unwrap_or_default()).into_owned();
            self.col2 = String::from_utf8_lossy(fields.get_field(1).unwrap_or_default()).into_owned();
            Ok(())
        }

        fn field_names() -> &'static [&'static str] {
            &["col1", "col2"]
        }
    }

    #[derive(Debug)]
    struct ErrFusedRow;

    impl<'record> crate::encoding::CsvDecode<'record> for ErrFusedRow {
        const FUSED_ARITY: Option<usize> = Some(1);

        fn csv_decode<R>(_record: &R) -> Result<Self, crate::error::Error>
        where
            R: crate::encoding::DecodeRecord<'record> + ?Sized,
        {
            Err(crate::error::Error::detailed(ErrorKind::Decode, "err"))
        }

        fn fused_decode(_fields: &crate::encoding::FusedFields<'record>) -> Result<Self, crate::error::Error> {
            Err(crate::error::Error::detailed(ErrorKind::Decode, "fused err"))
        }

        fn fused_decode_into(&mut self, _fields: &crate::encoding::FusedFields<'record>) -> Result<(), crate::error::Error> {
            Err(crate::error::Error::detailed(ErrorKind::Decode, "fused into err"))
        }

        fn field_names() -> &'static [&'static str] {
            &["col1"]
        }

        fn field_aliases() -> &'static [&'static [&'static str]] {
            &[&["c1", "col1"]]
        }
    }

    #[test]
    fn staged_record_handoff_delivers_staged_bytes_and_text_storage() {
        let input = b"col1,col2\nval1,val2\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(input).unwrap());
        #[cfg(any(test, feature = "std"))]
        assert!(!engine.has_failed());

        engine.cursor_end = 20;
        engine.staged_valid = true;
        let mut staged = Box::new(ByteRecord::new());
        staged.push_field(b"foo");
        engine.staged_record = Some(staged);
        let mut out = ByteRecord::new();
        engine.read_byte_record_into::<Dynamic>(input, &mut out).unwrap();
        assert_eq!(out.get(0), Some(&b"foo"[..]));

        assert!(engine.advance::<Dynamic>(input).unwrap());
        engine.cursor_end = 20;
        engine.staged_valid = true;
        let mut staged_text = Box::new(ByteRecord::new());
        staged_text.push_field(b"bar");
        engine.staged_record = Some(staged_text);
        let mut text_out = TextRecord::new();
        engine.read_text_record_into::<Dynamic>(input, &mut text_out).unwrap();
        assert_eq!(text_out.get(0), Some("bar"));

        let mut staged_eng = Engine::from_config(b"a,b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(staged_eng.advance::<Dynamic>(b"a,b\n").unwrap());
        staged_eng.cursor_end = 4;
        staged_eng.staged_valid = true;
        let mut staged_br = ByteRecord::new();
        staged_br.push_field(b"staged");
        staged_eng.staged_record = Some(Box::new(staged_br));
        let mut out_staged = ByteRecord::new();
        staged_eng.read_byte_record_into::<Dynamic>(b"a,b\n", &mut out_staged).unwrap();
        assert_eq!(&out_staged[0], b"staged");

        let mut staged_eng2 = Engine::from_config(b"a,b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(staged_eng2.advance::<Dynamic>(b"a,b\n").unwrap());
        staged_eng2.cursor_end = 4;
        staged_eng2.staged_valid = true;
        let mut staged_br2 = ByteRecord::new();
        staged_br2.push_field(b"staged2");
        staged_eng2.staged_record = Some(Box::new(staged_br2));
        let mut out_storage = RecordStorage::new();
        assert!(staged_eng2.try_take_staged_text_storage(b"a,b\n", &mut out_storage));
        assert_eq!(out_storage.len(), 1);

        let mut null_eng = Engine::from_config(b"a,\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        null_eng.nulls = Nulls::Mysql;
        assert!(null_eng.advance::<Dynamic>(b"a,\n").unwrap());
        let _ = null_eng.materialize_full::<Dynamic>(b"a,\n").unwrap();
        let mut null_storage = RecordStorage::new();
        assert!(null_eng.try_take_staged_text_storage(b"a,\n", &mut null_storage));
        assert_eq!(null_storage.len(), 2);
    }

    #[test]
    fn typed_decoding_covers_standard_fused_and_error_paths() {
        let row_input = b"col1,col2\nval1,val2\n";
        let mut unheaded_engine = Engine::from_config(row_input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(unheaded_engine.advance::<Dynamic>(row_input).unwrap());
        unheaded_engine.headers_initialized = false;
        assert_eq!(
            unheaded_engine
                .resolve_optional_typed_mapping(row_input, &["col1", "col2"], &[])
                .unwrap(),
            TypedMapping::Identity
        );

        let mut row_engine = Engine::from_config(row_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(row_engine.advance::<Dynamic>(row_input).unwrap());
        let decoded_row: TestRow = row_engine.decoded::<TestRow, Dynamic>(row_input).unwrap();
        assert_eq!(
            decoded_row,
            TestRow {
                col1: "val1".into(),
                col2: "val2".into()
            }
        );

        let mut row_engine2 = Engine::from_config(row_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(row_engine2.advance::<Dynamic>(row_input).unwrap());
        let mut target_row = TestRow {
            col1: String::new(),
            col2: String::new(),
        };
        row_engine2.decode_into::<TestRow, Dynamic>(row_input, &mut target_row).unwrap();
        assert_eq!(
            target_row,
            TestRow {
                col1: "val1".into(),
                col2: "val2".into()
            }
        );

        let mut fused_engine = Engine::from_config(row_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(fused_engine.advance::<Dynamic>(row_input).unwrap());
        let fused_res: FusedTestRow = fused_engine.decoded::<FusedTestRow, Dynamic>(row_input).unwrap();
        assert_eq!(
            fused_res,
            FusedTestRow {
                col1: "val1".into(),
                col2: "val2".into()
            }
        );

        let mut fused_engine2 = Engine::from_config(row_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(fused_engine2.advance::<Dynamic>(row_input).unwrap());
        let mut fused_target = FusedTestRow {
            col1: String::new(),
            col2: String::new(),
        };
        fused_engine2
            .decode_into::<FusedTestRow, Dynamic>(row_input, &mut fused_target)
            .unwrap();
        assert_eq!(
            fused_target,
            FusedTestRow {
                col1: "val1".into(),
                col2: "val2".into()
            }
        );

        let mut err_fused_engine = Engine::from_config(row_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(err_fused_engine.advance::<Dynamic>(row_input).unwrap());
        assert_eq!(
            err_fused_engine.decoded::<ErrFusedRow, Dynamic>(row_input).unwrap_err().kind(),
            ErrorKind::Decode
        );
    }

    #[test]
    fn alias_mapping_cache_key_distinguishes_alias_sets_and_lengths() {
        static FUSED_ALIASES: &[&[&str]] = &[&["c1"], &["c2"]];
        static OTHER_ALIASES: &[&[&str]] = &[&["other1"], &["other2"]];

        #[derive(Debug)]
        struct AliasFusedRow;

        impl<'record> crate::encoding::CsvDecode<'record> for AliasFusedRow {
            const FUSED_ARITY: Option<usize> = Some(2);

            fn csv_decode<R>(_record: &R) -> Result<Self, crate::error::Error>
            where
                R: crate::encoding::DecodeRecord<'record> + ?Sized,
            {
                Ok(Self)
            }

            fn fused_decode(_fields: &crate::encoding::FusedFields<'record>) -> Result<Self, crate::error::Error> {
                Ok(Self)
            }

            fn field_names() -> &'static [&'static str] {
                &["col1", "col2"]
            }

            fn field_aliases() -> &'static [&'static [&'static str]] {
                FUSED_ALIASES
            }
        }

        let row_input = b"col1,col2\nval1,val2\n";
        let mut alias_engine = Engine::from_config(row_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(alias_engine.advance::<Dynamic>(row_input).unwrap());
        alias_engine.decoded::<AliasFusedRow, Dynamic>(row_input).unwrap();

        let (cached_names, cached_aliases, _) = alias_engine.typed_mapping.as_ref().unwrap();
        assert!(!Engine::cached_identity_matches(
            cached_names,
            cached_aliases,
            &["col1", "col2"],
            OTHER_ALIASES,
        ));
        assert!(!Engine::cached_identity_matches(
            cached_names,
            cached_aliases,
            &["col1", "col2"],
            &[&["c1"]],
        ));
    }

    #[test]
    fn poisoned_engine_refuses_typed_and_serde_decodes() {
        let row_input = b"col1,col2\nval1,val2\n";
        let mut failed_engine = Engine::from_config(row_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        failed_engine.failed = true;
        assert!(failed_engine.is_done(row_input));
        let mut sink = TestRow {
            col1: String::new(),
            col2: String::new(),
        };
        assert_eq!(
            failed_engine
                .decode_with_mapping::<_, Dynamic>(row_input, &TypedMapping::Identity, &mut sink)
                .unwrap_err()
                .kind(),
            ErrorKind::ParserFailed
        );
        #[cfg(any(test, feature = "serde"))]
        {
            #[derive(Debug, ::serde::Deserialize)]
            struct SerdeRow {
                #[expect(dead_code, reason = "the test expects ParserFailed before deserialization returns a row")]
                col1: String,
            }
            assert_eq!(
                failed_engine.deserialized::<SerdeRow, Dynamic>(row_input).unwrap_err().kind(),
                ErrorKind::ParserFailed
            );
        }

        let malformed = b"\"bad\n";
        let mut mal_fused_eng = Engine::from_config(malformed, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(mal_fused_eng.advance::<Dynamic>(malformed).unwrap());
        assert_eq!(
            mal_fused_eng.decoded::<FusedTestRow, Dynamic>(malformed).unwrap_err().kind(),
            ErrorKind::UnterminatedQuotedField
        );
        // Directly at the engine decode boundary, a second decode refuses
        // instead of reparsing the poisoned engine.
        assert!(mal_fused_eng.failed);
        assert_eq!(
            mal_fused_eng
                .decode_with_mapping::<_, Dynamic>(malformed, &TypedMapping::Identity, DecodeNew::<FusedTestRow>::new())
                .unwrap_err()
                .kind(),
            ErrorKind::ParserFailed
        );
    }

    #[test]
    fn malformed_headers_and_rows_propagate_typed_decode_errors() {
        let bad_hdr_data = b"\"unterminated header\nval1,val2\n";
        let mut bad_engine_fused = Engine::from_config(bad_hdr_data, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        bad_engine_fused.cursor_start = 0;
        bad_engine_fused.cursor_end = NO_OFFSET;
        assert_eq!(
            bad_engine_fused.decoded::<FusedTestRow, Dynamic>(bad_hdr_data).unwrap_err().kind(),
            ErrorKind::UnterminatedQuotedField
        );

        let mut bad_engine_fused2 = Engine::from_config(bad_hdr_data, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        bad_engine_fused2.cursor_start = 0;
        bad_engine_fused2.cursor_end = NO_OFFSET;
        let mut f_target = FusedTestRow {
            col1: String::new(),
            col2: String::new(),
        };
        assert_eq!(
            bad_engine_fused2
                .decode_into::<FusedTestRow, Dynamic>(bad_hdr_data, &mut f_target)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );

        let mut bad_engine_non_fused = Engine::from_config(bad_hdr_data, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        bad_engine_non_fused.cursor_start = 0;
        bad_engine_non_fused.cursor_end = NO_OFFSET;
        assert_eq!(
            bad_engine_non_fused.decoded::<TestRow, Dynamic>(bad_hdr_data).unwrap_err().kind(),
            ErrorKind::UnterminatedQuotedField
        );

        let mut bad_engine_non_fused2 = Engine::from_config(bad_hdr_data, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        bad_engine_non_fused2.cursor_start = 0;
        bad_engine_non_fused2.cursor_end = NO_OFFSET;
        let mut nf_target = TestRow {
            col1: String::new(),
            col2: String::new(),
        };
        assert_eq!(
            bad_engine_non_fused2
                .decode_into::<TestRow, Dynamic>(bad_hdr_data, &mut nf_target)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );

        let lim_input = b"col1,col2\ntoolongvalue1,val2\n";
        let mut lim_engine = Engine::from_config(lim_input, ParserSettings::headed(Dialect::default(), Limits::new(100, 5, 10)));
        assert!(lim_engine.advance::<Dynamic>(lim_input).unwrap());
        assert_eq!(
            lim_engine.decoded::<FusedTestRow, Dynamic>(lim_input).unwrap_err().kind(),
            ErrorKind::FieldTooLarge { limit: 5 }
        );

        let malformed = b"\"bad\n";
        let mut mal_into_eng = Engine::from_config(malformed, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(mal_into_eng.advance::<Dynamic>(malformed).unwrap());
        let mut target_row = TestRow {
            col1: String::new(),
            col2: String::new(),
        };
        assert_eq!(
            mal_into_eng
                .decode_into::<TestRow, Dynamic>(malformed, &mut target_row)
                .unwrap_err()
                .kind(),
            ErrorKind::UnterminatedQuotedField
        );

        let mut lim_eng = Engine::from_config(
            b"12345,67890\n",
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 10)),
        );
        assert!(lim_eng.advance::<Dynamic>(b"12345,67890\n").unwrap());
        let mut row = FusedTestRow {
            col1: String::new(),
            col2: String::new(),
        };
        assert_eq!(
            lim_eng.decode_into::<_, Dynamic>(b"12345,67890\n", &mut row).unwrap_err().kind(),
            ErrorKind::FieldTooLarge { limit: 2 }
        );
    }

    #[test]
    fn fold_plain_record_materialization_cache_seek_candidate_and_utf8_errors_behave_as_expected() {
        let input = b"col1,col2\nval1,val2\n";
        let mut fold_engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        fold_engine.folded_upto = 0;
        fold_engine.location = 5;
        fold_engine.fold_plain_record::<Dynamic>(0, true);
        assert_eq!(fold_engine.folded_lines, 1);
        assert_eq!(fold_engine.folded_upto, 5);
        fold_engine.fold_plain_record::<Dynamic>(10, true);
        assert_eq!(fold_engine.folded_lines, 1);

        let semi_dialect = Dialect {
            record_ending: RecordEnding::Byte(b';'),
            ..Dialect::CSV
        };
        let mut semi_engine = Engine::from_config(input, ParserSettings::unheaded(semi_dialect, Limits::DEFAULT));
        semi_engine.folded_upto = 0;
        semi_engine.location = 5;
        semi_engine.fold_plain_record::<Dynamic>(0, true);
        assert_eq!(semi_engine.folded_lines, 0);

        let mut mat_engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(mat_engine.advance::<Dynamic>(input).unwrap());
        let (r1, _) = mat_engine.materialize_full::<Dynamic>(input).unwrap();
        let (r2, _) = mat_engine.materialize_full::<Dynamic>(input).unwrap();
        assert_eq!(r1, r2);

        let seek_input = b"\"some,quoted\ntext\",123\ntarget,456\n";
        let mut seek_engine = Engine::from_config(seek_input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let (hit, skipped) = seek_engine.seek_candidate(seek_input, &Literal::new(*b"target"));
        assert!(hit < seek_input.len());
        assert!(!skipped);

        let bad_utf8_input = b"val1,\xFF\xFE\n";
        let mut utf8_engine = Engine::from_config(bad_utf8_input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(utf8_engine.advance::<Dynamic>(bad_utf8_input).unwrap());
        let mut text_rec = TextRecord::new();
        assert!(matches!(
            utf8_engine
                .read_text_record_into::<Dynamic>(bad_utf8_input, &mut text_rec)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidUtf8(_)
        ));
    }

    #[test]
    #[should_panic(expected = "no current record")]
    fn test_read_owned_eof() {
        let input = b"";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.cursor_start = 0;
        engine.cursor_end = NO_OFFSET;
        let mut out = ByteRecord::new();
        let _ = engine.read_owned::<Dynamic>(input, &mut out);
    }

    #[test]
    #[should_panic(expected = "no current record")]
    fn test_read_text_storage_eof() {
        let input = b"";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.cursor_start = 0;
        engine.cursor_end = NO_OFFSET;
        let mut storage = RecordStorage::new();
        let _ = engine.read_text_storage::<Dynamic>(input, &mut storage);
    }

    #[test]
    fn seek_candidate_preserves_record_boundaries_across_scan_paths() {
        for skipped_len in [8, 95, 96, 97, 160] {
            let mut input = vec![b'x'; skipped_len];
            input[1] = b'\n';
            input[skipped_len - 2] = b'\n';
            input.extend_from_slice(b"TARGET");

            let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            let (hit, skipped) = engine.seek_candidate(&input, &Literal::new(*b"TARGET"));

            assert_eq!(hit, skipped_len, "skipped length {skipped_len}");
            assert!(skipped, "skipped length {skipped_len}");
            assert_eq!(engine.byte_offset(), skipped_len - 1);
            assert_eq!(engine.record_index, 2);
        }

        let quoted = b"a\n\"quoted\nTARGET";
        let mut engine = Engine::from_config(quoted, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(engine.seek_candidate(quoted, &Literal::new(*b"TARGET")), (10, false));
        assert_eq!(engine.byte_offset(), 0);
        assert_eq!(engine.record_index, 0);

        let absent = b"abc";
        let mut engine = Engine::from_config(absent, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(engine.seek_candidate(absent, &Literal::new(*b"TARGET")), (absent.len(), false));
        assert_eq!(engine.byte_offset(), 0);
        assert_eq!(engine.record_index, 0);
    }

    #[test]
    fn borrowed_record_accessors_encoding_and_iterator_are_exact() {
        let input = b"alpha,\"b,c\",caf\xc3\xa9\n,\xff,last\n";
        let first_end = 18;
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));

        assert!(engine.advance::<Dynamic>(input).unwrap());
        {
            let record = engine.record::<Dynamic>(input).unwrap();
            assert_eq!(record.byte_range(), 0..first_end);
            assert_eq!(record.index(), 0);
            assert_eq!(record.len(), 3);
            assert_eq!(record.get(0), Some(b"alpha".as_slice()));
            assert_eq!(record.get(1), Some(b"b,c".as_slice()));
            assert_eq!(record.get_str(2).unwrap(), Some("caf\u{e9}"));
            assert_eq!(record.get(0).unwrap().as_ptr(), input.as_ptr());
            assert_eq!(
                record.get(1).unwrap().as_ptr(),
                input[7..].as_ptr(),
                "an unescaped quoted field must borrow the input"
            );

            let mut fields = (&record).into_iter();
            assert_eq!(fields.size_hint(), (3, Some(3)));
            assert_eq!(fields.next(), Some(b"alpha".as_slice()));
            assert_eq!(fields.next(), Some(b"b,c".as_slice()));
            assert_eq!(fields.next(), Some("caf\u{e9}".as_bytes()));
            assert_eq!(fields.next(), None);
            assert_eq!(fields.next(), None);
            assert_eq!(fields.size_hint(), (0, Some(0)));
        }
        assert_eq!(engine.byte_offset(), first_end);
        assert_eq!(engine.location(input).byte, first_end);

        let mut bytes = ByteRecord::new();
        engine.read_byte_record_into::<Dynamic>(input, &mut bytes).unwrap();
        assert_eq!(bytes.byte_range(), 0..first_end);
        assert_eq!(bytes.index(), 0);
        assert_eq!(
            bytes.iter().collect::<Vec<_>>(),
            [b"alpha".as_slice(), b"b,c".as_slice(), "caf\u{e9}".as_bytes()]
        );

        assert!(engine.advance::<Dynamic>(input).unwrap());
        {
            let record = engine.record::<Dynamic>(input).unwrap();
            assert_eq!(record.byte_range(), first_end..input.len());
            assert_eq!(record.index(), 1);
            assert_eq!(record.get(0), Some(b"".as_slice()));
            record.get_str(1).unwrap_err();
            assert_eq!(record.get(2), Some(b"last".as_slice()));
        }
        assert!(!engine.advance::<Dynamic>(input).unwrap());
        assert!(!engine.advance::<Dynamic>(input).unwrap());
        assert!(engine.is_done(input));
        assert_eq!(engine.byte_offset(), input.len());
        assert_eq!(engine.location(input).record, 2);
    }

    #[test]
    fn owned_views_preserve_nulls_ranges_indices_and_utf8_errors() {
        let input = b"\\N,,ok\nnext,row,\xff\n";
        let dialect = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        settings.format_tag = FormatTag::Custom;
        let mut engine = Engine::from_config(input, settings);

        assert!(engine.advance::<Dynamic>(input).unwrap());
        let mut bytes = ByteRecord::new();
        engine.read_byte_record_into::<Dynamic>(input, &mut bytes).unwrap();
        assert_eq!(bytes.byte_range(), 0..7);
        assert_eq!(bytes.index(), 0);
        assert_eq!(bytes.is_null(0), Some(true));
        assert_eq!(bytes.is_null(1), Some(false));
        assert_eq!(bytes.get(2), Some(b"ok".as_slice()));

        let mut text = TextRecord::new();
        engine.read_text_record_into::<Dynamic>(input, &mut text).unwrap();
        assert_eq!(text.byte_range(), 0..7);
        assert_eq!(text.index(), 0);
        assert_eq!(text.is_null(0), Some(true));
        assert_eq!(text.get(1), Some(""));
        assert_eq!(text.get(2), Some("ok"));

        assert!(engine.advance::<Dynamic>(input).unwrap());
        let error = engine.read_text_record_into::<Dynamic>(input, &mut text).unwrap_err();
        assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)));
        assert_eq!(error.location().byte, 7);
        assert_eq!(error.location().record, 1);
        assert_eq!(error.location().field, 2);
    }

    #[test]
    fn reclaim_scratch_keeps_the_documented_floor() {
        let input = b"a\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.spans.reserve(100_000);
        engine.spans.scratch_reserve(100_000);
        let before_spans = engine.spans.capacity();
        let before_scratch = engine.spans.scratch_capacity();

        engine.reclaim_scratch();

        assert!(engine.spans.capacity() >= 8 * 1024);
        assert!(engine.spans.capacity() <= before_spans);
        assert!(engine.spans.scratch_capacity() >= 8 * 1024);
        assert!(engine.spans.scratch_capacity() <= before_scratch);
        let after_first_spans = engine.spans.capacity();
        let after_first_scratch = engine.spans.scratch_capacity();
        engine.reclaim_scratch();
        assert!(engine.spans.capacity() >= 8 * 1024);
        assert!(engine.spans.capacity() <= after_first_spans);
        assert!(engine.spans.scratch_capacity() >= 8 * 1024);
        assert!(engine.spans.scratch_capacity() <= after_first_scratch);
    }

    #[test]
    fn materialization_state_machine_reports_each_transition() {
        let input = b"a,b\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        panic::catch_unwind(panic::AssertUnwindSafe(|| engine.check_materialized())).unwrap_err();

        engine.cursor_start = 2;
        engine.cursor_end = 5;
        engine.cursor_index = 7;
        engine.staged_valid = false;
        engine.staged_form_owned = true;
        assert_eq!(engine.check_materialized(), Some((2..5, 7)));
        assert!(engine.staged_form_owned);

        engine.cursor_end = NO_OFFSET;
        engine.staged_valid = true;
        assert_eq!(engine.check_materialized(), None);
        assert!(!engine.staged_valid);
        assert!(!engine.staged_form_owned);

        engine.cursor_end = 5;
        engine.staged_valid = true;
        engine.staged_form_owned = true;
        assert_eq!(engine.check_materialized(), None);
        assert!(!engine.staged_valid);
        assert!(!engine.staged_form_owned);
    }

    #[test]
    fn long_quote_seek_fallback_leaves_engine_at_record_start() {
        let mut input = vec![b'x'; 104];
        input[3] = b'\n';
        input[97] = b'"';
        input.extend_from_slice(b"TARGET");
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(engine.seek_candidate(&input, &Literal::new(*b"TARGET")), (104, false));
        assert_eq!(engine.byte_offset(), 0);
        assert_eq!(engine.record_index, 0);
    }

    #[test]
    fn staged_views_expose_state_nulls_metadata_and_reserved_capacity() {
        let input = b"\\N,a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t,u,v,w,x,y,z\n";
        let dialect = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        settings.format_tag = FormatTag::Custom;
        let mut engine = Engine::from_config(input, settings);

        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let mut output = ByteRecord::new();
            engine.try_take_staged_byte_record(input, &mut output)
        }))
        .unwrap_err();

        assert!(engine.advance::<Dynamic>(input).unwrap());
        let range = engine.materialize_full::<Dynamic>(input).unwrap().0;
        let record = Record::new(engine.spans.resolved(input), range.clone(), 0).with_null_aware(true);
        let mut expected = RecordStorage::with_capacity(record.len(), range.len());
        for index in 0..record.len() {
            let (field, is_null) = record.spans.get_entry(index).unwrap();
            if is_null {
                expected.append_null_field();
            } else {
                expected.append_field(field);
            }
        }

        let mut output = RecordStorage::new();
        assert!(engine.try_take_staged_text_storage(input, &mut output));
        assert!(engine.staged_form_owned);
        assert_eq!(output.byte_range(), range);
        assert_eq!(output.index(), 0);
        assert!(output.null_aware());
        assert_eq!(output.is_null(0), Some(true));
        assert_eq!(output.field_capacity(), expected.field_capacity());
        assert_eq!(output.byte_capacity(), expected.byte_capacity());

        let mut staged = ByteRecord::new();
        staged.push_field(b"staged");
        engine.staged_record = Some(Box::new(staged));
        engine.staged_valid = true;
        engine.cursor_end = input.len();
        let mut bytes = ByteRecord::new();
        assert!(engine.try_take_staged_byte_record(input, &mut bytes));
        assert_eq!(bytes.get(0), Some(b"staged".as_slice()));
        assert!(!engine.staged_valid);
        assert_eq!(engine.cursor_end, NO_OFFSET);
    }

    #[test]
    fn access_helpers_define_identity_null_error_and_reclaim_boundaries() {
        static NAMES: [&str; 2] = ["a", "b"];
        static SAME_NAMES: &[&str] = &NAMES;
        static ALIASES: [&[&str]; 2] = [&["aa"], &["bb"]];
        static SAME_ALIASES: &[&[&str]] = &ALIASES;
        static OTHER_NAMES: [&str; 2] = ["a", "b"];
        static OTHER_ALIASES: [&[&str]; 2] = [&["aa"], &["bb"]];
        let other_names = &OTHER_NAMES[..];
        let other_aliases = &OTHER_ALIASES[..];

        assert!(Engine::cached_identity_matches(&NAMES, &ALIASES, SAME_NAMES, SAME_ALIASES));
        assert!(!Engine::cached_identity_matches(&NAMES, &ALIASES, other_names, SAME_ALIASES));
        assert!(!Engine::cached_identity_matches(&NAMES, &ALIASES, SAME_NAMES, other_aliases));
        assert!(!Engine::cached_identity_matches(&NAMES, &ALIASES, &["a"], &[&["aa"]]));
        assert!(Engine::cached_identity_matches(&NAMES, &[], SAME_NAMES, &[]));

        let input = b"a\nb";
        let location = Engine::record_error_location(input, 1, 0, 2, 9);
        assert_eq!(
            location,
            Location {
                byte: 2,
                line: 2,
                record: 9,
                field: 0,
            }
        );

        let none = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(!none.distinguishes_nulls());
        let mut mysql = none;
        mysql.nulls = Nulls::Mysql;
        assert!(mysql.distinguishes_nulls());

        assert!(!Engine::should_reclaim_engine_buffer(8 * 1024, 0));
        assert!(!Engine::should_reclaim_engine_buffer(32 * 1024, 0));
        assert!(Engine::should_reclaim_engine_buffer(32 * 1024 + 1, 0));
        assert!(!Engine::should_reclaim_engine_buffer(40_000, 10_000));
        assert!(Engine::should_reclaim_engine_buffer(40_001, 10_000));
    }

    #[test]
    fn read_owned_rewinds_to_the_positioned_record() {
        let input = b"first,row\nsecond,row\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(input).unwrap());
        engine.location = input.len();

        let mut output = ByteRecord::new();
        engine.read_owned::<Dynamic>(input, &mut output).unwrap();

        assert_eq!(output.iter().collect::<Vec<_>>(), [b"first".as_slice(), b"row".as_slice()]);
        assert_eq!(output.byte_range(), 0..10);
        assert_eq!(output.index(), 0);
    }

    #[test]
    fn third_round_error_locations_use_the_exact_origin_and_start() {
        assert_eq!(
            Engine::record_error_location(b"\nX", 5, 0, 1, 7),
            Location {
                byte: 1,
                line: 6,
                record: 7,
                field: 0,
            }
        );
        assert_eq!(
            Engine::record_error_location(b"X\nY", 5, 0, 1, 8),
            Location {
                byte: 1,
                line: 5,
                record: 8,
                field: 0,
            }
        );
    }

    #[test]
    fn third_round_text_staging_requires_position_and_swaps_every_state_value() {
        let input = b"a\n";
        let mut unpositioned = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let mut output = RecordStorage::new();
            unpositioned.try_take_staged_text_storage(input, &mut output)
        }))
        .unwrap_err();

        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.cursor_start = 0;
        engine.cursor_end = input.len();
        engine.cursor_index = 4;
        engine.staged_valid = true;
        let mut staged = ByteRecord::new();
        staged.push_null();
        staged.push_field(b"new");
        engine.staged_record = Some(Box::new(staged));

        let mut output = RecordStorage::new();
        output.append_field(b"old");
        assert!(engine.try_take_staged_text_storage(input, &mut output));
        assert_eq!(output.len(), 2);
        assert_eq!(output.is_null(0), Some(true));
        assert_eq!(output.get(1), Some(b"new".as_slice()));
        assert!(!engine.staged_valid);
        assert_eq!(engine.cursor_end, NO_OFFSET);
        assert_eq!(engine.staged_record.as_ref().unwrap().get(0), Some(b"old".as_slice()));
    }

    #[test]
    fn third_round_byte_staging_distinguishes_swap_and_copy_paths() {
        let input = b"a,b\n";
        let mut swapped = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        swapped.cursor_start = 0;
        swapped.cursor_end = input.len();
        swapped.staged_valid = true;
        let mut staged = ByteRecord::new();
        staged.push_field(b"staged");
        swapped.staged_record = Some(Box::new(staged));
        let mut output = ByteRecord::new();
        assert!(swapped.try_take_staged_byte_record(input, &mut output));
        assert_eq!(output.get(0), Some(b"staged".as_slice()));
        assert!(!swapped.staged_valid);
        assert_eq!(swapped.cursor_end, NO_OFFSET);

        let mut copied = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(copied.advance::<Dynamic>(input).unwrap());
        copied.materialize_full::<Dynamic>(input).unwrap();
        assert!(!copied.staged_form_owned);
        let mut output = ByteRecord::new();
        assert!(copied.try_take_staged_byte_record(input, &mut output));
        assert!(copied.staged_form_owned);
        assert_eq!(output.iter().collect::<Vec<_>>(), [b"a".as_slice(), b"b".as_slice()]);
    }

    #[test]
    fn third_round_copied_text_storage_preserves_null_awareness() {
        let input = b"\\N,x\n";
        let dialect = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        settings.format_tag = FormatTag::Custom;
        let mut engine = Engine::from_config(input, settings);
        assert!(engine.advance::<Dynamic>(input).unwrap());
        engine.materialize_full::<Dynamic>(input).unwrap();

        let mut output = RecordStorage::new();
        assert!(engine.try_take_staged_text_storage(input, &mut output));
        assert!(output.null_aware());
        assert_eq!(output.is_null(0), Some(true));
        assert_eq!(output.get(1), Some(b"x".as_slice()));

        let input = b"x,y\n";
        let dialect = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        settings.format_tag = FormatTag::Custom;
        let mut engine = Engine::from_config(input, settings);
        assert!(engine.advance::<Dynamic>(input).unwrap());
        engine.materialize_full::<Dynamic>(input).unwrap();
        let mut output = RecordStorage::new();
        assert!(engine.try_take_staged_text_storage(input, &mut output));
        assert!(output.null_aware());
        assert_eq!(output.is_null(0), Some(false));
        assert_eq!(output.is_null(1), Some(false));
    }

    #[test]
    fn third_round_fused_mapping_and_decode_paths_are_observable() {
        static NAMES: &[&str] = &["value"];

        #[derive(Debug, Eq, PartialEq)]
        struct PathProbe(u8);

        impl<'record> crate::encoding::CsvDecode<'record> for PathProbe {
            const FUSED_ARITY: Option<usize> = Some(1);

            fn csv_decode<R>(_record: &R) -> Result<Self, Error>
            where
                R: crate::encoding::DecodeRecord<'record> + ?Sized,
            {
                Ok(Self(1))
            }

            fn csv_decode_into<R>(&mut self, _record: &R) -> Result<(), Error>
            where
                R: crate::encoding::DecodeRecord<'record> + ?Sized,
            {
                self.0 = 2;
                Ok(())
            }

            fn fused_decode(_fields: &FusedFields<'record>) -> Result<Self, Error> {
                Ok(Self(3))
            }

            fn fused_decode_into(&mut self, _fields: &FusedFields<'record>) -> Result<(), Error> {
                self.0 = 4;
                Ok(())
            }

            fn field_names() -> &'static [&'static str] {
                NAMES
            }
        }

        let headed_input = b"value\nx\n";
        let mut cold = Engine::from_config(headed_input, ParserSettings::headed(Dialect::default(), Limits::DEFAULT));
        assert!(!cold.headers_initialized);
        assert!(matches!(
            cold.resolve_optional_typed_mapping(headed_input, NAMES, &[]).unwrap(),
            TypedMapping::Identity
        ));
        assert!(cold.headers_initialized);
        assert!(cold.header_record.is_some());
        assert!(matches!(cold.typed_mapping, Some((_, _, TypedMapping::Identity))));

        let mut unheaded = Engine::from_config(b"x\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(unheaded.header_record.is_none());
        assert!(matches!(
            unheaded.resolve_optional_typed_mapping(b"x\n", NAMES, &[]).unwrap(),
            TypedMapping::Identity
        ));

        let input = b"x\n";
        let mut decoded = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(decoded.advance::<Dynamic>(input).unwrap());
        assert_eq!(decoded.decoded::<PathProbe, Dynamic>(input).unwrap(), PathProbe(3));

        let mut decoded_into = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(decoded_into.advance::<Dynamic>(input).unwrap());
        let mut output = PathProbe(0);
        decoded_into.decode_into::<PathProbe, Dynamic>(input, &mut output).unwrap();
        assert_eq!(output, PathProbe(4));
    }

    #[test]
    fn third_round_reclaim_uses_exact_capacities_and_live_field_count() {
        let input = b"";

        let mut scratch = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        scratch.spans.scratch_reserve(16 * 1024);
        let scratch_capacity = scratch.spans.scratch_capacity();
        assert!((8 * 1024..=32 * 1024).contains(&scratch_capacity));
        scratch.reclaim_scratch();
        assert_eq!(scratch.spans.scratch_capacity(), scratch_capacity);

        let mut exact = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        exact.spans = SpanStorage::with_capacity(32 * 1024);
        assert_eq!(exact.spans.capacity(), 32 * 1024);
        exact.reclaim_scratch();
        assert_eq!(exact.spans.capacity(), 32 * 1024);

        let mut over = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        over.spans = SpanStorage::with_capacity(32 * 1024 + 1);
        let before_over = over.spans.capacity();
        assert!(before_over > 32 * 1024);
        over.reclaim_scratch();
        assert!(over.spans.capacity() >= 8 * 1024);
        assert!(over.spans.capacity() <= before_over);

        let mut live = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        live.spans = SpanStorage::with_capacity(32 * 1024 + 1);
        for _ in 0..8 * 1024 {
            assert!(live.spans.try_push_input_bounded(0..0, false, 9_000, 0));
        }
        assert_eq!(live.spans.len(), 8 * 1024);
        let before_live = live.spans.capacity();
        assert!(before_live > 32 * 1024);
        live.reclaim_scratch();
        assert!(live.spans.capacity() >= live.spans.len());
        assert!(live.spans.capacity() <= before_live);
    }

    #[cfg(any(test, feature = "index"))]
    #[test]
    fn indexed_line_accessor_uses_the_requested_byte() {
        let input = b"a\nb\nc";
        let engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(engine.line_for_offset(input, 0), 1);
        assert_eq!(engine.line_for_offset(input, 1), 1);
        assert_eq!(engine.line_for_offset(input, 2), 2);
        assert_eq!(engine.line_for_offset(input, 4), 3);
    }
}
