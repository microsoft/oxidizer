// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The borrowed parse path, which spans fields in the input.

use super::*;

#[cfg(test)]
std::thread_local! {
    static BORROWED_QUOTED_KERNEL_CALLS: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
    static BORROWED_LIMIT_FIELD_CHECKS: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
    static BORROWED_STRUCTURAL_BLOCKS: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
    static BORROWED_NULL_KERNEL_PASSES: core::cell::Cell<usize> = const {
        core::cell::Cell::new(0)
    };
}

#[cfg(all(test, target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
std::thread_local! {
    static NATIVE_INITIAL_KERNEL_WORK: core::cell::Cell<(usize, usize)> = const {
        core::cell::Cell::new((0, 0))
    };
}

#[cfg(all(test, target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
fn note_native_plain_classification() {
    NATIVE_INITIAL_KERNEL_WORK.with(|count| {
        let (plain_masks, quote_prefixes) = count.get();
        count.set((plain_masks + 1, quote_prefixes));
    });
}

#[cfg(test)]
mod remediation_tests;
#[cfg(any(
    test,
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use coseva_unsafe::record::BorrowedQuoted;

#[derive(Clone, Copy)]
struct QuotedFieldConfig {
    escape: Escape,
    quote: u8,
    delimiter: u8,
    delimiter_tail: Tail,
    terminator: u8,
    ending_tail: Tail,
    record_ending: RecordEnding,
    permits_any_backslash: bool,
    permits_trailing_ws: bool,
}

/// Input, from the record start, that the borrowed fast paths need and probe.
///
/// This is one 64-byte kernel block. A record start with less input left
/// skips the plain borrowed kernel. When the vector kernels decline a
/// comma-delimited record or are unavailable, a quote within these bytes sends
/// the record to the quoted borrowed parser, and a record whose first quote
/// lies further on falls through to the next parser. A longer probe finds
/// later quotes but scans more of every quote-free record for nothing.
/// `benches/tuning.rs` compares 32/64/128 on isolated plain 16-field records;
/// it does not determine the best quote-probe distance for every quote layout.
#[cfg(any(
    test,
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
pub(super) const DEFAULT_BORROWED_PROBE: usize = {
    #[cfg(any(test, feature = "benchmarking"))]
    {
        coseva_unsafe::tuning::threshold(option_env!("COSEVA_TUNE_DEFAULT_BORROWED_PROBE"), 64, 32, 512, 1)
    }
    #[cfg(not(any(test, feature = "benchmarking")))]
    {
        64
    }
};
/// How many records may follow a quoted one on the borrowed path before the
/// plain kernel is tried again.
///
/// A quoted record that tries the plain kernel first pays for a declined
/// attempt. A quote-free record inside the run pays for the quote-aware
/// kernel in place of the plain one. `benches/tuning.rs` compares 8/16/32 on
/// periodic quoted/plain transitions, not every distribution of quoted runs.
#[cfg(any(
    test,
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
#[cfg_attr(
    feature = "benchmarking",
    expect(clippy::cast_possible_truncation, reason = "the benchmark override is checked to be in 1..=255")
)]
pub(super) const BORROWED_QUOTE_RUN: u8 = {
    #[cfg(any(test, feature = "benchmarking"))]
    {
        coseva_unsafe::tuning::threshold(option_env!("COSEVA_TUNE_BORROWED_QUOTE_RUN"), 16, 1, 255, 1) as u8
    }
    #[cfg(not(any(test, feature = "benchmarking")))]
    {
        16
    }
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlainFinishKind {
    None,
    Required,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnquotedParserKind {
    Runtime,
    General,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OwnedWriteKind {
    Short,
    General,
}

impl Engine {
    #[cfg(test)]
    #[inline]
    fn default_plain_borrowed_candidate(input: &[u8], record_start: usize) -> bool {
        input.len().saturating_sub(record_start) >= DEFAULT_BORROWED_PROBE
    }

    #[cfg(any(
        test,
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    fn default_quoted_probe(input: &[u8], record_start: usize) -> Option<&[u8]> {
        if input.len().saturating_sub(record_start) < DEFAULT_BORROWED_PROBE {
            return None;
        }
        let end = record_start + DEFAULT_BORROWED_PROBE;
        Some(&input[record_start..end])
    }

    /// Whether a record may try the batched kernels before the general
    /// parser.
    ///
    /// A leading quote rules a record out unless the dialect has the
    /// quote-aware kernel, which reads quoted fields in place.
    #[inline]
    fn plain_record_candidate<F: CsvFormat>(&self, first: u8) -> bool {
        self.fmt_plain_kernel::<F>()
            && (!self.fmt_quoting_enabled::<F>()
                || first != self.fmt_quote::<F>()
                || self.is_csv_format::<F>()
                || self.kernel_delimiter::<F>().is_some())
    }

    #[inline]
    fn plain_finish_kind<F: CsvFormat>(&self) -> PlainFinishKind {
        if self.fmt_record_pass::<F>() {
            PlainFinishKind::Required
        } else {
            PlainFinishKind::None
        }
    }

    #[inline]
    fn borrowed_scan_end(&self, input_len: usize, record_start: usize) -> usize {
        cmp::min(
            input_len,
            record_start.saturating_add(self.limits.max_record_bytes.saturating_add(1)),
        )
    }

    #[inline]
    fn unquoted_parser_kind<F: CsvFormat>(&self) -> UnquotedParserKind {
        if self.fmt_general_parsing::<F>() {
            UnquotedParserKind::General
        } else {
            UnquotedParserKind::Runtime
        }
    }

    #[inline]
    fn owned_write_kind<const SHORT: bool>(field: &[u8]) -> OwnedWriteKind {
        if SHORT && field.len() <= 3 {
            OwnedWriteKind::Short
        } else {
            OwnedWriteKind::General
        }
    }

    #[inline]
    fn resume_after_unquoted_escape(input: &[u8], at: usize) -> usize {
        if input.get(at + 1).is_some() { at + 2 } else { at + 1 }
    }

    #[cfg(any(
        test,
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keep the borrowed-kernel dispatch and its per-commit progress observations together in the caller"
    )]
    fn try_parse_batched_borrowed<const DELIMITER: u8>(&mut self, input: &[u8], record_start: usize) -> Option<bool> {
        if !self.batched_plain {
            return None;
        }
        let allow_quoted_fast = self.owned_parser.is_some() || self.borrowed_fast_nulls;
        if !allow_quoted_fast && self.borrowed_quotes != 0 {
            self.borrowed_quotes -= 1;
            return Some(false);
        }
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        ))]
        {
            let plain_declined_on_quote = if self.borrowed_quotes == 0 && input.len().saturating_sub(record_start) >= 32 {
                match try_parse_default_borrowed_plain_cached::<DELIMITER>(input, record_start, &mut self.spans, &mut self.plain_mask_cache)
                {
                    Ok(consumed) => {
                        #[cfg(test)]
                        assert!(consumed > 0 && consumed <= input.len() - record_start);
                        #[cfg(all(test, target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                        note_native_plain_classification();
                        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "unchecked selection requires DEFAULT limits and no unquoted escape, so batched_plain_valid returns true without searching input or spans")]
                        if !self.batched_plain_unchecked && !self.batched_plain_valid(input, record_start, consumed) {
                            self.spans.clear_spans();
                            self.borrowed_quotes = BORROWED_QUOTE_RUN;
                            return Some(false);
                        }
                        self.location = record_start + consumed;
                        // The marker is consulted only at the window edge.
                        if self.location == input.len() {
                            self.note_terminated();
                        }
                        self.fold_plain_record_terminator(record_start, true, b'\n');
                        return Some(true);
                    }
                    Err(reason) => {
                        #[cfg(all(test, target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                        if reason == PlainDecline::Quote {
                            note_native_plain_classification();
                        }
                        reason == PlainDecline::Quote
                    }
                }
            } else {
                true
            };
            if !allow_quoted_fast {
                if input.len() - record_start >= DEFAULT_BORROWED_PROBE {
                    if self.dialect.escape.unquoted_byte().is_some() {
                        self.borrowed_quotes = BORROWED_QUOTE_RUN;
                    }
                    return Some(false);
                }
                return None;
            }
            if plain_declined_on_quote
                && self.dialect.escape == Escape::DoubleQuote
                && let Some((consumed, quoted, lines)) = {
                    #[cfg(test)]
                    BORROWED_QUOTED_KERNEL_CALLS.set(BORROWED_QUOTED_KERNEL_CALLS.get() + 1);
                    try_parse_default_borrowed_quoted::<DELIMITER>(input, record_start, &mut self.spans, self.windowed)
                }
            {
                #[cfg(test)]
                assert!(consumed > 0 && consumed <= input.len() - record_start);
                #[cfg(all(test, target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                NATIVE_INITIAL_KERNEL_WORK.with(|count| {
                    let (plain_masks, quote_prefixes) = count.get();
                    count.set((plain_masks, quote_prefixes + 1));
                });
                self.location = record_start + consumed;
                self.note_terminated();
                if self.windowed {
                    self.fold_record_lines(record_start, lines);
                } else if !quoted {
                    self.fold_plain_record_terminator(record_start, true, b'\n');
                }
                if quoted {
                    self.borrowed_quotes = BORROWED_QUOTE_RUN;
                } else {
                    self.borrowed_quotes = self.borrowed_quotes.saturating_sub(1);
                }
                return Some(true);
            }
        }

        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "on every production target the preceding !allow_quoted_fast branch has already returned")]
        if allow_quoted_fast && DELIMITER == b',' {
            return self.try_parse_default_borrowed_fallback(input, record_start);
        }
        None
    }

    #[cfg(any(
        test,
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    fn try_parse_default_borrowed_fallback(&mut self, input: &[u8], record_start: usize) -> Option<bool> {
        #[cfg(test)]
        let previous_location = self.location;
        if self.dialect.escape == Escape::DoubleQuote
            && Self::default_quoted_probe(input, record_start).is_some_and(|probe| find1_near(b'"', probe).is_some())
            && let BorrowedQuoted::Parsed { consumed, terminated } =
                try_parse_default_borrowed_record(input, record_start, &mut self.spans, self.limits)
        {
            self.location = record_start + consumed;
            #[cfg(test)]
            assert!(
                self.location > previous_location,
                "a parsed fallback record must advance the engine cursor"
            );
            if terminated {
                self.note_terminated();
            } else {
                self.clear_terminated();
            }
            return Some(true);
        }
        None
    }

    #[cfg(any(
        test,
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    fn batched_plain_valid(&self, input: &[u8], start: usize, consumed: usize) -> bool {
        if let Some(escape) = self.dialect.escape.unquoted_byte()
            && find1(
                escape,
                &input[start
                    ..
                    // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "the sole production caller supplies a plain-kernel record ending in LF, which cannot equal its unquoted escape byte")]
                    start + consumed],
            )
            .is_some()
        {
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        }
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "successful native plain records already respect DEFAULT limits, and their record-width shortcut avoids any span iteration")]
        if self.limits == Limits::DEFAULT {
            return true;
        }
        consumed <= self.limits.max_record_bytes
            && self.spans.len() <= self.limits.max_fields
            && (consumed <= self.limits.max_field_bytes
                || self.spans.iter().all(|span| {
                    #[cfg(test)]
                    BORROWED_LIMIT_FIELD_CHECKS.set(BORROWED_LIMIT_FIELD_CHECKS.get() + 1);
                    span.range().len() <= self.limits.max_field_bytes
                }))
    }

    #[inline]
    pub(super) fn parse_record<F: CsvFormat>(&mut self, input: &[u8], record_start: usize, header: bool) -> Result<(), Error> {
        if self.plain_record_candidate::<F>(input[record_start]) {
            match self.try_parse_borrowed_plain::<F>(input, record_start) {
                Ok(true) => {
                    match self.plain_finish_kind::<F>() {
                        PlainFinishKind::None => {}
                        PlainFinishKind::Required => {
                            self.finish_plain_record::<F>(input, record_start, header)?;
                        }
                    }
                    self.validate_field_count(input, self.spans.len())?;
                    return Ok(());
                }
                Ok(false) => {}
                Err(_) => self.restart_record(record_start),
            }
        }
        // Only records the plain kernel declines get here. Folding dispatch
        // here keeps plain input on its single body, which measured 25
        // instructions per record cheaper.
        let parse: fn(&mut Self, &[u8], usize, bool) -> Result<(), Error> = const {
            if F::OPTIONS.is_some() {
                Self::parse_record_fields::<F>
            } else {
                Self::parse_record_fields_runtime
            }
        };
        parse(self, input, record_start, header)
    }

    fn parse_record_fields_runtime(&mut self, input: &[u8], record_start: usize, header: bool) -> Result<(), Error> {
        match self.format_kind {
            FormatKind::Csv => self.parse_record_fields::<Csv>(input, record_start, header),
            FormatKind::Tsv => self.parse_record_fields::<Tsv>(input, record_start, header),
            FormatKind::Other => self.parse_record_fields::<Dynamic>(input, record_start, header),
        }
    }

    fn parse_record_fields<F: CsvFormat>(&mut self, input: &[u8], record_start: usize, header: bool) -> Result<(), Error> {
        loop {
            self.skip_delimiter_spaces::<F>(input, record_start)?;
            let record_end = if input.get(self.location) == Some(&self.fmt_quote::<F>()) && self.fmt_quoting_enabled::<F>() {
                self.parse_quoted_field::<F>(input, record_start)?
            } else {
                self.parse_unquoted_field::<F>(input, record_start, header)?
            };
            if record_end {
                if self.unquoted_parser_kind::<F>() != UnquotedParserKind::General {
                    self.mark_null_spans::<F>(input, header);
                }
                self.validate_field_count(input, self.spans.len())?;
                return Ok(());
            }
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[inline]
    fn try_parse_named_batched_borrowed<F: CsvFormat>(&mut self, input: &[u8], record_start: usize) -> Option<bool> {
        match self.plain_delimiter::<F>() {
            Some(b',') => self.try_parse_batched_borrowed::<b','>(input, record_start),
            Some(b'\t') => self.try_parse_batched_borrowed::<b'\t'>(input, record_start),
            Some(b';') => self.try_parse_batched_borrowed::<b';'>(input, record_start),
            Some(b'|') => self.try_parse_batched_borrowed::<b'|'>(input, record_start),
            _ => None,
        }
    }

    #[inline]
    fn try_parse_borrowed_plain<F: CsvFormat>(&mut self, input: &[u8], record_start: usize) -> Result<bool, Error> {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
        ))]
        if let Some(res) = self.try_parse_named_batched_borrowed::<F>(input, record_start) {
            return Ok(res);
        }
        if input[record_start] == b'"' && (self.is_csv_format::<F>() || self.kernel_delimiter::<F>().is_some()) {
            return Ok(false);
        }

        // The scan stops one byte past the record limit, so an oversized record
        // is reported there instead of scanned to the end of the input.
        let scan_end = self.borrowed_scan_end(input.len(), record_start);
        let mut structural = StructuralScanner::resume(
            &input[..scan_end],
            self.fmt_delimiter::<F>(),
            self.fmt_quote::<F>(),
            self.fmt_terminator::<F>(),
            record_start,
        );
        let mut field_start = record_start;
        for mut block in &mut structural {
            #[cfg(test)]
            BORROWED_STRUCTURAL_BLOCKS.set(BORROWED_STRUCTURAL_BLOCKS.get() + 1);
            while let Some((cursor, byte)) = block.next_match() {
                if byte == self.fmt_delimiter::<F>() {
                    self.push_span(input, Source::Input, field_start..cursor, cursor, false)?;
                    field_start = cursor + 1;
                } else if byte == self.fmt_quote::<F>()
                    && self.fmt_quoting_enabled::<F>()
                    && (cursor == field_start || !self.fmt_permits_unquoted_quotes::<F>())
                {
                    self.spans.clear_spans();
                    return Ok(false);
                } else if byte == self.fmt_terminator::<F>() {
                    // The one commit point, and so the one place this dialect
                    // can be judged. An escape byte anywhere in the record
                    // means the kernel's answer may be wrong -- it escapes the
                    // next byte, which can be a delimiter the kernel split on,
                    // a terminator it stopped at, or neither, in which case the
                    // field still has to be unescaped rather than borrowed.
                    // Bailing before anything is committed is what keeps this
                    // to a `spans.clear()`, exactly as the quote case above.
                    if let Some(escape) = self.fmt_unquoted_escape::<F>()
                        && find1(escape, &input[record_start..cursor]).is_some()
                    {
                        self.spans.clear_spans();
                        return Ok(false);
                    }
                    let field_end = if self.fmt_strips_cr::<F>() && cursor > field_start && input[cursor - 1] == b'\r' {
                        cursor - 1
                    } else {
                        cursor
                    };
                    self.push_span(input, Source::Input, field_start..field_end, cursor, false)?;
                    self.location = cursor + 1;
                    self.note_terminated();
                    self.check_record_limit(input, record_start, self.location)?;
                    self.fold_plain_record::<F>(record_start, true);
                    return Ok(true);
                }
            }
        }
        if scan_end < input.len() {
            return Err(self.error(
                input,
                ErrorKind::RecordTooLarge {
                    limit: self.limits.max_record_bytes,
                },
                scan_end,
            ));
        }
        // The second commit point: a final record the input ends in the middle
        // of, which never reaches the terminator branch above and so needs the
        // same escape test.
        if let Some(escape) = self.fmt_unquoted_escape::<F>()
            && find1(escape, &input[record_start..scan_end]).is_some()
        {
            self.spans.clear_spans();
            return Ok(false);
        }
        self.push_span(input, Source::Input, field_start..scan_end, scan_end, false)?;
        self.location = scan_end;
        self.clear_terminated();
        self.check_record_limit(input, record_start, self.location)?;
        self.fold_plain_record::<F>(record_start, false);
        Ok(true)
    }

    /// Discard what the plain kernel built for a record it failed on, so the
    /// general parser reads the record again from its start.
    ///
    /// The kernel checks limits where it finds separators, and it splits on
    /// escaped delimiters. It can therefore name a different limit or byte
    /// than the general parser, or reject a record the general parser
    /// accepts. The general parser is the reference, so its result is the
    /// one reported.
    #[cold]
    #[inline(never)]
    fn restart_record(&mut self, record_start: usize) {
        self.spans.clear_spans();
        self.location = record_start;
    }

    /// Re-mark the spans of a plain record whose dialect spells some fields
    /// NULL.
    ///
    /// A pass over the finished record keeps NULL policy out of the kernel.
    /// Inlining the test costs `3.2%` on ordinary `Nulls::None` input by
    /// perturbing LLVM's scan-loop inlining.
    ///
    /// Only unquoted fields can be NULL, so a quoted `""` or `\N` stays an
    /// ordinary value. Spans carry that distinction, which is what lets this
    /// run after the fact rather than inside either parser.
    ///
    /// Spans resolving into the scratch buffer are skipped: those fields have
    /// been unescaped, so their bytes are no longer the raw ones the NULL
    /// sentinel is spelled in, and `\\N` would otherwise read as the NULL
    /// `\N`. Their NULL status was already settled from the raw bytes by
    /// [`Self::push_general_unquoted_span`], which is the only thing that
    /// unescapes an unquoted field.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "for a static Nulls::None format the guard folds to nothing, which is the whole point of taking the format as a parameter"
    )]
    fn mark_null_spans<F: CsvFormat>(&mut self, input: &[u8], header: bool) {
        // Ordered so that a format known at compile time to have no NULLs
        // drops the whole call, and a runtime-configured one settles it with
        // one compare rather than reading `header` first.
        let nulls = self.fmt_nulls::<F>();
        // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "mark_null_spans_cold performs no iteration or mutation for Nulls::None")]
        if matches!(nulls, Nulls::None) || header {
            return;
        }
        self.mark_null_spans_cold(input, nulls);
    }

    /// Enforce [`RecordEnding::CrLf`] over a record the plain kernel produced.
    ///
    /// The kernel stops at `\n` and strips a `\r` before it for either newline
    /// dialect, so a well-formed `CrLf` record comes out of it already correct.
    /// What is left is the rejection this dialect exists for: a record ended by
    /// a bare `\n`, and a `\r` anywhere other than immediately before that
    /// `\n`. Both are decided by looking at the finished record, which is what
    /// keeps the kernel byte-identical -- the same reason
    /// [`Self::mark_null_spans`] is a pass rather than a test inside the scan.
    ///
    /// One search over the record answers both questions, because a stray `\r`
    /// always precedes the terminator and so is always the earlier complaint,
    /// which is the order the general parser reports them in too.
    #[cold]
    #[inline(never)]
    fn finish_plain_record_runtime(
        &mut self,
        input: &[u8],
        record_start: usize,
        header: bool,
        is_crlf: bool,
        nulls: Nulls,
    ) -> Result<(), Error> {
        if is_crlf {
            self.validate_crlf(input, record_start)?;
        }
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "mark_null_spans_cold performs no iteration or mutation for Nulls::None")]
        if !matches!(nulls, Nulls::None) && !header {
            #[cfg(target_arch = "x86_64")]
            if matches!(nulls, Nulls::Mysql) && self.plain_mask_cache.certified_no_byte(input, record_start, self.location, b'\\') {
                return Ok(());
            }
            self.mark_null_spans_cold(input, nulls);
        }
        Ok(())
    }

    #[inline]
    fn finish_plain_record<F: CsvFormat>(&mut self, input: &[u8], record_start: usize, header: bool) -> Result<(), Error> {
        self.finish_plain_record_runtime(
            input,
            record_start,
            header,
            self.fmt_record_ending::<F>() == RecordEnding::CrLf,
            self.fmt_nulls::<F>(),
        )
    }

    fn validate_crlf(&self, input: &[u8], record_start: usize) -> Result<(), Error> {
        let end = self.location;
        // A record the kernel ran off the end of has no terminator to judge;
        // one it stopped at ends with the `\n` it stopped on.
        let terminated = end > record_start && input.get(end - 1) == Some(&b'\n');
        let (search_end, lf) = if terminated {
            let lf = end - 1;
            let carriage = lf > record_start && input[lf - 1] == b'\r';
            (if carriage { lf - 1 } else { lf }, Some(lf))
        } else {
            (end, None)
        };
        if let Some(offset) = find1(b'\r', &input[record_start..search_end]) {
            let at = record_start + offset;
            // The general parser blames the field it was scanning, so the
            // stray byte's own field is the one to name -- not the count of
            // fields the kernel went on to finish, which is what the plain
            // `error` helper would use.
            let field = self.spans.iter().position(|span| span.range().end > at).unwrap_or(0);
            return Err(self.error_for(input, ErrorKind::InvalidRecordEnding(b'\r'), at, field));
        }
        match lf {
            // A record ended by a bare `\n` is blamed on its last field, which
            // is the one the general parser was scanning when it arrived.
            Some(lf) if search_end == lf => {
                let field = self.spans.len().saturating_sub(1);
                Err(self.error_for(input, ErrorKind::InvalidRecordEnding(b'\n'), lf, field))
            }
            _ => Ok(()),
        }
    }

    #[cold]
    pub(super) fn mark_null_spans_cold(&mut self, input: &[u8], nulls: Nulls) {
        match nulls {
            Nulls::None => {}
            Nulls::PostgresCsv => self.spans.mark_input_nulls_empty(),
            Nulls::Mysql => {
                #[cfg(test)]
                BORROWED_NULL_KERNEL_PASSES.set(BORROWED_NULL_KERNEL_PASSES.get() + 1);
                self.spans.mark_input_nulls_mysql(input);
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the last six arguments are the dialect bytes and flags the caller resolves from `F`; grouping them would add a struct that only this call uses"
    )]
    // #[gamma::skip(fn_value.ok, reason = "interrupted campaign: timeout or out of memory")]
    fn parse_unquoted_field_runtime(
        &mut self,
        input: &[u8],
        record_start: usize,
        delimiter: u8,
        quote: u8,
        terminator: u8,
        quoting_enabled: bool,
        permits_unquoted_quotes: bool,
        strips_cr: bool,
    ) -> Result<bool, Error> {
        let field_start = self.location;
        let scan_end = self.scan_end(input, record_start, field_start);
        let remaining = &input[self.location..scan_end];
        let special = if quoting_enabled && !permits_unquoted_quotes {
            find3_near(delimiter, quote, terminator, remaining)
        } else {
            find2_near(delimiter, terminator, remaining)
        }
        .map(|relative| self.location + relative);

        let at = match special {
            Some(at) => at,
            None if strips_cr && self.window_splits_crlf(input, field_start, scan_end) => scan_end,
            None => {
                self.check_scan_end(input, scan_end, record_start, field_start)?;
                self.push_span(input, Source::Input, field_start..scan_end, scan_end, false)?;
                self.location = scan_end;
                self.clear_terminated();
                return Ok(true);
            }
        };

        let byte = input[at];
        if byte == quote {
            // #[gamma::skip(result.err_to_ok, reason = "interrupted campaign: timeout or out of memory")]
            return Err(self.error(input, ErrorKind::UnexpectedQuote, at));
        }
        let terminated = byte == terminator;
        let field_end = if terminated && strips_cr && at > field_start && input[at - 1] == b'\r' {
            at - 1
        } else {
            at
        };
        self.push_span(input, Source::Input, field_start..field_end, at, false)?;
        self.location = at + 1;
        if terminated {
            self.note_terminated();
        }
        self.check_record_limit(input, record_start, self.location)?;
        Ok(terminated)
    }

    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn parse_unquoted_field<F: CsvFormat>(&mut self, input: &[u8], record_start: usize, header: bool) -> Result<bool, Error> {
        match self.unquoted_parser_kind::<F>() {
            UnquotedParserKind::General => self.parse_general_unquoted_field(input, record_start, header),
            UnquotedParserKind::Runtime => self.parse_unquoted_field_runtime(
                input,
                record_start,
                self.fmt_delimiter::<F>(),
                self.fmt_quote::<F>(),
                self.fmt_terminator::<F>(),
                self.fmt_quoting_enabled::<F>(),
                self.fmt_permits_unquoted_quotes::<F>(),
                self.fmt_strips_cr::<F>(),
            ),
        }
    }

    /// General-purpose unquoted field scan for [`RecordEnding::CrLf`], the
    /// escape styles that apply outside quotes, and non-default [`Nulls`].
    ///
    /// Resolve once which extra stop bytes are needed so each dialect class
    /// gets a single-pass loop with only its required needles.
    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn parse_general_unquoted_field(&mut self, input: &[u8], record_start: usize, header: bool) -> Result<bool, Error> {
        if matches!(self.dialect.record_ending, RecordEnding::CrLf) || self.dialect.escape.escapes_unquoted() {
            self.general_unquoted_field::<true>(input, record_start, header)
        } else {
            self.general_unquoted_field::<false>(input, record_start, header)
        }
    }

    /// The next byte in `remaining` that could end the field being scanned.
    ///
    /// Fold the dialect's extra stop byte into the same comparison chain
    /// rather than making a second pass over the field. Only a `CrLf` dialect
    /// that also escapes outside quotes needs five needles, and that
    /// combination composes the last one here as `also`.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "this is one iteration of the scan loop's body, lifted out for readability only, and must fold back into it"
    )]
    fn find_stop_byte(
        &self,
        remaining: &[u8],
        has_extra: bool,
        allow_quote_search: bool,
        record_ending: u8,
        extra: u8,
        also: Option<u8>,
    ) -> Option<usize> {
        let found = match (has_extra, allow_quote_search) {
            (true, true) => find4_near(self.dialect.delimiter, self.dialect.quote, record_ending, extra, remaining),
            (true, false) => find3_near(self.dialect.delimiter, record_ending, extra, remaining),
            (false, true) => find3_near(self.dialect.delimiter, self.dialect.quote, record_ending, remaining),
            (false, false) => find2_near(self.dialect.delimiter, record_ending, remaining),
        };
        match also {
            Some(escape) => earliest(found, find1_near(escape, remaining)),
            None => found,
        }
    }

    /// One dialect class of [`Self::parse_general_unquoted_field`].
    ///
    /// `EXTRA` selects whether the scan carries the additional bare-`\r` or
    /// `\` stop byte. The rare dialect that wants both fuses the first and
    /// composes the second.
    #[expect(
        clippy::too_many_lines,
        reason = "one scan loop over an unquoted field's stop bytes, with every separator and escape case inline"
    )]
    // #[gamma::skip(fn_value.ok, reason = "interrupted campaign: timeout or out of memory")]
    fn general_unquoted_field<const EXTRA: bool>(&mut self, input: &[u8], record_start: usize, header: bool) -> Result<bool, Error> {
        let field_start = self.location;
        let mut cursor = field_start;
        // The first byte whose `\r` may still be a stripped line-ending byte:
        // one an escape consumed is content.
        let mut strippable_from = field_start;
        let mut first_escape: Option<usize> = None;
        let mut multi_escape = false;
        let allow_quote_search = self.syntax.quoting_enabled() && !self.syntax.permits_unquoted_quotes();
        let record_ending = self.dialect.record_ending.byte();
        let crlf = self.dialect.record_ending == RecordEnding::CrLf;
        let unquoted_escape = self.dialect.escape.unquoted_byte();
        let extra = if crlf {
            b'\r'
        } else {
            // #[gamma::skip(fallback.unwrap_or_to_default, literal.byte_to_distinct, literal.byte_to_nul, reason = "EXTRA without CRLF implies an unquoted escape is present; otherwise the scanner ignores this unused fallback byte")]
            unquoted_escape.unwrap_or(b'\\')
        };
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "without CRLF the primary extra is already the unquoted escape, so adding it again as the second extra changes no matching byte or scanner pass")]
        let both_extras = crlf && unquoted_escape.is_some();
        let bare_lf = self.dialect.record_ending == RecordEnding::Newline;
        // What confirms a separator whose lead byte the scan found. Both are
        // empty for every single-byte dialect, so `confirms` is a constant
        // `true` there and the `width` below is a constant one.
        let delimiter_tail = self.dialect.delimiter_tail();
        let ending_tail = self.dialect.ending_tail();
        loop {
            let scan_end = self.scan_end(input, record_start, field_start);
            let at = if
            // #[gamma::skip(cond.always_false, relational.ge_to_gt, reason = "interrupted campaign: timeout or out of memory")]
            cursor >= scan_end {
                // An escape is the only way to overshoot scan_end; it also
                // moves strippable_from past it, excluding this exception.
                if !(bare_lf && scan_end > strippable_from && self.window_splits_crlf(input, field_start, scan_end)) {
                    self.check_scan_end(input, scan_end, record_start, field_start)?;
                    self.push_general_unquoted_span(input, field_start, scan_end, scan_end, header, first_escape, multi_escape)?;
                    self.location = scan_end;
                    self.clear_terminated();
                    return Ok(true);
                }
                scan_end
            } else {
                let remaining = &input[cursor..scan_end];
                let found = self.find_stop_byte(
                    remaining,
                    EXTRA,
                    allow_quote_search,
                    record_ending,
                    extra,
                    both_extras.then(|| {
                        // #[gamma::skip(fallback.unwrap_or_to_default, literal.byte_to_distinct, literal.byte_to_nul, reason = "both_extras implies unquoted_escape.is_some(), so this closure never uses the fallback byte")]
                        unquoted_escape.unwrap_or(b'\\')
                    }),
                );
                let Some(relative) = found else {
                    // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = scan_end;
                    continue;
                };
                cursor + relative
            };
            let byte = input[at];

            if unquoted_escape == Some(byte) {
                if first_escape.is_none() {
                    first_escape = Some(at);
                } else {
                    multi_escape = true;
                }
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                cursor = Self::resume_after_unquoted_escape(input, at);
                strippable_from = cursor;
                continue;
            }
            // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "when quote search is disabled the scanner cannot return the quote: validated delimiter, ending, and escape leads differ from it, and the extra CR needle is used only for strict CRLF, which also forbids a CR quote")]
            if allow_quote_search && byte == self.dialect.quote {
                return Err(self.error(input, ErrorKind::UnexpectedQuote, at));
            }
            if crlf && byte == b'\r' {
                if input.get(at + 1) == Some(&b'\n') {
                    self.push_general_unquoted_span(input, field_start, at, at, header, first_escape, multi_escape)?;
                    self.location = at + 2;
                    self.note_terminated();
                    self.check_record_limit(input, record_start, self.location)?;
                    return Ok(true);
                }
                // #[gamma::skip(result.err_to_ok, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                return Err(self.error(input, ErrorKind::InvalidRecordEnding(b'\r'), at));
            }
            if byte == record_ending {
                if crlf {
                    // #[gamma::skip(result.err_to_ok, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    return Err(self.error(input, ErrorKind::InvalidRecordEnding(b'\n'), at));
                }
                if !ending_tail.confirms(&input[at + 1..]) {
                    // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    cursor = at + 1;
                    continue;
                }
                let field_end = if bare_lf && at > strippable_from && input[at - 1] == b'\r' {
                    at - 1
                } else {
                    at
                };
                self.push_general_unquoted_span(input, field_start, field_end, at, header, first_escape, multi_escape)?;
                self.location = at + ending_tail.width();
                self.note_terminated();
                self.check_record_limit(input, record_start, self.location)?;
                return Ok(true);
            }
            debug_assert_eq!(
                byte, self.dialect.delimiter,
                "a stop byte that is not an escape, quote, or record ending must be the delimiter"
            );
            if !delimiter_tail.confirms(&input[at + 1..]) {
                // #[gamma::skip(arith.add_to_mul, literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                cursor = at + 1;
                continue;
            }
            self.push_general_unquoted_span(input, field_start, at, at, header, first_escape, multi_escape)?;
            self.location = at + delimiter_tail.width();
            self.check_record_limit(input, record_start, self.location)?;
            return Ok(false);
        }
    }

    /// Finalize a general-path unquoted field, applying NULL detection and
    /// `MySQL` escape decoding.
    ///
    /// [`Nulls::Mysql`] checks the raw field bytes, so headers and escaped
    /// `\\N` are not mistaken for explicit NULLs.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates per-field call overhead in the general unquoted field loop"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "internal parser helper taking field bounds and pre-scanned escape metadata"
    )]
    fn push_general_unquoted_span(
        &mut self,
        input: &[u8],
        field_start: usize,
        field_end: usize,
        at: usize,
        header: bool,
        first_escape: Option<usize>,
        multi_escape: bool,
    ) -> Result<(), Error> {
        // #[gamma::skip(logical.and_remove_right, tag = "equivalent", reason = "with Nulls::None neither sentinel branch matches and the unchanged field is pushed without extra scans or allocations")]
        if !header && self.nulls != Nulls::None {
            let len = field_end - field_start;
            if self.nulls == Nulls::Mysql && &input[field_start..field_end] == b"\\N" {
                return self.push_null_span(input, field_start, at);
            }
            if self.nulls == Nulls::PostgresCsv && len == 0 {
                return self.push_null_span(input, field_start, at);
            }
        }
        if let Some(first_escape) = first_escape
            && let Some(escape) = self.dialect.escape.unquoted_byte()
        {
            return self.push_unescaped_span(input, escape, field_start, field_end, first_escape, multi_escape, at);
        }
        self.push_span(input, Source::Input, field_start..field_end, at, false)
    }

    /// Decode the unquoted-field escapes in `field_start..field_end` into
    /// `self.scratch` and push a `Scratch` span.
    ///
    /// A trailing lone escape byte is copied through literally, matching
    /// `MySQL`'s tolerant text-import behavior and Python's, which both treat
    /// an escape with nothing after it as an ordinary byte.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal parser helper taking field bounds and pre-scanned escape metadata"
    )]
    fn push_unescaped_span(
        &mut self,
        input: &[u8],
        escape: u8,
        field_start: usize,
        field_end: usize,
        first_escape: usize,
        multi_escape: bool,
        at: usize,
    ) -> Result<(), Error> {
        let mysql = self.dialect.escape == Escape::Mysql;
        let scratch_start = self.spans.scratch_len();
        if multi_escape {
            self.spans.scratch_reserve(field_end - field_start);
            self.spans.scratch_extend_from_slice(&input[field_start..first_escape]);
            let mut cursor = first_escape;
            let mut segment_start = first_escape;
            while let Some(relative) = find1(escape, &input[cursor..field_end]) {
                let backslash = cursor + relative;
                self.spans.scratch_extend_from_slice(&input[segment_start..backslash]);
                if backslash + 1 < field_end {
                    let escaped = input[backslash + 1];
                    self.spans.scratch_push(if mysql { mysql_unescape_byte(escaped) } else { escaped });
                    // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                    // #[gamma::skip(literal.int_to_zero, reason = "interrupted campaign: timeout or out of memory")]
                    cursor = backslash + 2;
                } else {
                    self.spans.scratch_push(escape);
                    // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                    // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, reason = "interrupted campaign: timeout or out of memory")]
                    cursor =
                    // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                    backslash +
                    1;
                }
                segment_start = cursor;
            }
            self.spans.scratch_extend_from_slice(&input[segment_start..field_end]);
        } else {
            let decoded = if first_escape + 1 < field_end {
                let escaped = input[first_escape + 1];
                if mysql { mysql_unescape_byte(escaped) } else { escaped }
            } else {
                escape
            };
            let suffix_start = (first_escape + 2).min(field_end);
            self.spans
                .scratch_extend_unescaped_single(&input[field_start..first_escape], decoded, &input[suffix_start..field_end]);
        }
        self.check_scratch_limit(input, scratch_start, at)?;
        self.push_span(input, Source::Scratch, scratch_start..self.spans.scratch_len(), at, false)
    }

    /// Push a zero-length span marking an explicit NULL field.
    ///
    /// NULL fields carry no bytes, so only the field-count limit applies. It
    /// is reported at `at`, the byte that ended the field, as for any other
    /// unquoted field.
    fn push_null_span(&mut self, input: &[u8], field_start: usize, at: usize) -> Result<(), Error> {
        if self.spans.len() == self.limits.max_fields {
            return Err(self.error(
                input,
                ErrorKind::TooManyFields {
                    limit: self.limits.max_fields,
                },
                at,
            ));
        }
        self.spans.push_null(field_start);
        Ok(())
    }

    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
    fn parse_quoted_field<F: CsvFormat>(&mut self, input: &[u8], record_start: usize) -> Result<bool, Error> {
        let config = QuotedFieldConfig {
            escape: self.fmt_escape::<F>(),
            quote: self.fmt_quote::<F>(),
            delimiter: self.fmt_delimiter::<F>(),
            delimiter_tail: self.fmt_delimiter_tail::<F>(),
            terminator: self.fmt_terminator::<F>(),
            ending_tail: self.fmt_ending_tail::<F>(),
            record_ending: self.fmt_record_ending::<F>(),
            permits_any_backslash: self.fmt_permits_any_backslash_escape::<F>(),
            permits_trailing_ws: self.fmt_permits_trailing_whitespace::<F>(),
        };
        self.parse_quoted_field_runtime(input, record_start, config)
    }

    // #[gamma::skip(fn_value.ok, reason = "interrupted campaign: timeout or out of memory")]
    fn parse_quoted_field_runtime(&mut self, input: &[u8], record_start: usize, config: QuotedFieldConfig) -> Result<bool, Error> {
        let field_index = self.spans.len();
        if field_index == self.limits.max_fields {
            return Err(self.error(
                input,
                ErrorKind::TooManyFields {
                    limit: self.limits.max_fields,
                },
                self.location,
            ));
        }
        let content_start = self.location + 1;
        let mut segment_start = content_start;
        let mut cursor = content_start;
        let scratch_start = self.spans.scratch_len();
        let mut copied = false;

        loop {
            let scan_end = self.scan_end(input, record_start, content_start);
            // A doubled quote whose first byte ends the window moves the
            // cursor one byte past it, under a field limit or a record limit.
            let Some(remaining) = input.get(cursor..scan_end) else {
                // #[gamma::skip(result.err_to_ok, reason = "interrupted campaign: timeout or out of memory")]
                return Err(self
                    .check_scan_end(input, scan_end, record_start, content_start)
                    .expect_err("a doubled quote past the scan window exceeds a limit"));
            };
            let found = match config.escape {
                Escape::DoubleQuote => find1_near(config.quote, remaining),
                Escape::Backslash(escape) | Escape::Unquoted(escape) => find2_near(config.quote, escape, remaining),
                Escape::Mysql => find2_near(config.quote, b'\\', remaining),
            }
            .map(|relative| cursor + relative);

            let Some(at) = found else {
                self.check_scan_end(input, scan_end, record_start, content_start)?;
                return Err(self.error(input, ErrorKind::UnterminatedQuotedField, scan_end));
            };
            let byte = input[at];
            match config.escape {
                Escape::DoubleQuote if input.get(at + 1) == Some(&config.quote) => {
                    self.copy_segment(input, &mut copied, content_start, segment_start..at);
                    self.spans.scratch_push(config.quote);
                    self.check_scratch_limit(input, scratch_start, at)?;
                    cursor = at + 2;
                    segment_start = cursor;
                }
                Escape::Backslash(escape) if byte == escape => {
                    let Some(&escaped) = input.get(at + 1) else {
                        // #[gamma::skip(result.err_to_ok, reason = "interrupted campaign: timeout or out of memory")]
                        return Err(self.error(input, ErrorKind::InvalidEscape(escape), at));
                    };
                    if escaped != config.quote && escaped != escape && !config.permits_any_backslash {
                        // #[gamma::skip(result.err_to_ok, reason = "interrupted campaign: timeout or out of memory")]
                        return Err(self.error(input, ErrorKind::InvalidEscape(escaped), at + 1));
                    }
                    self.copy_segment(input, &mut copied, content_start, segment_start..at);
                    self.spans.scratch_push(escaped);
                    self.check_scratch_limit(input, scratch_start, at)?;
                    cursor = at + 2;
                    segment_start = cursor;
                }
                // The two styles that also escape outside quotes accept any
                // byte after the escape, unlike `Backslash` above. They differ
                // only in whether that byte goes through `MySQL`'s alphabet.
                escape_style if escape_style.unquoted_byte() == Some(byte) => {
                    let Some(&escaped) = input.get(at + 1) else {
                        // #[gamma::skip(result.err_to_ok, reason = "interrupted campaign: timeout or out of memory")]
                        return Err(self.error(input, ErrorKind::UnterminatedQuotedField, scan_end));
                    };
                    self.copy_segment(input, &mut copied, content_start, segment_start..at);
                    self.spans.scratch_push(if escape_style == Escape::Mysql {
                        mysql_unescape_byte(escaped)
                    } else {
                        escaped
                    });
                    self.check_scratch_limit(input, scratch_start, at)?;
                    cursor = at + 2;
                    segment_start = cursor;
                }
                _ => {
                    if copied {
                        // Quote-search bounds prove this segment is in the input.
                        let segment = &input[segment_start..at];
                        self.spans.scratch_extend_from_slice(segment);
                    }
                    let span = if copied { Source::Scratch } else { Source::Input };
                    let range = if copied {
                        scratch_start..self.spans.scratch_len()
                    } else {
                        content_start..at
                    };
                    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "entry checked the unchanged field count; the quote scan and each scratch append already bounded this decoded field width")]
                    self.push_span(input, span, range, at, true)?;
                    return self.finish_quoted_field_runtime(input, record_start, at + 1, config);
                }
            }

            debug_assert_eq!(self.spans.len(), field_index, "a quoted field pushes its span only once it closes");
        }
    }

    fn finish_quoted_field_runtime(
        &mut self,
        input: &[u8],
        record_start: usize,
        after_quote: usize,
        config: QuotedFieldConfig,
    ) -> Result<bool, Error> {
        let after_quote = Self::skip_post_quote_whitespace_runtime(input, after_quote, config.permits_trailing_ws);
        let Some(&next) = input.get(after_quote) else {
            self.location = after_quote;
            self.clear_terminated();
            self.check_record_limit(input, record_start, self.location)?;
            return Ok(true);
        };
        let delimiter_tail = config.delimiter_tail;
        if next == config.delimiter && delimiter_tail.confirms(&input[after_quote + 1..]) {
            self.location = after_quote + delimiter_tail.width();
            // The next field's scan window ends at the record limit, so a
            // start past that limit must be rejected here.
            self.check_record_limit(input, record_start, self.location)?;
            return Ok(false);
        }
        let ending_tail = config.ending_tail;
        if config.record_ending != RecordEnding::CrLf && next == config.terminator && ending_tail.confirms(&input[after_quote + 1..]) {
            self.location = after_quote + ending_tail.width();
            self.note_terminated();
            self.check_record_limit(input, record_start, self.location)?;
            return Ok(true);
        }
        if matches!(config.record_ending, RecordEnding::Newline | RecordEnding::CrLf)
            && next == b'\r'
            && input.get(after_quote + 1) == Some(&b'\n')
        {
            self.location = after_quote + 2;
            self.note_terminated();
            self.check_record_limit(input, record_start, self.location)?;
            return Ok(true);
        }
        if config.record_ending == RecordEnding::CrLf && matches!(next, b'\r' | b'\n') {
            // The same bare CR or LF after an unquoted field is an invalid
            // record ending blamed on that field, so it is here too.
            let field = self.spans.len().saturating_sub(1);
            return Err(self.error_for(input, ErrorKind::InvalidRecordEnding(next), after_quote, field));
        }
        Err(self.error(input, ErrorKind::UnexpectedByteAfterQuote(next), after_quote))
    }

    fn skip_post_quote_whitespace_runtime(input: &[u8], mut location: usize, permits_trailing_ws: bool) -> usize {
        if !permits_trailing_ws {
            return location;
        }
        while matches!(input.get(location), Some(b' ' | b'\t')) {
            // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            location += 1;
        }
        location
    }

    pub(super) fn skip_compatible_post_quote_whitespace<F: CsvFormat>(&self, input: &[u8], location: usize) -> usize {
        Self::skip_post_quote_whitespace_runtime(input, location, self.fmt_permits_trailing_whitespace::<F>())
    }

    fn copy_segment(&mut self, input: &[u8], copied: &mut bool, content_start: usize, segment: Range<usize>) {
        // The offsets come from callers rather than from this function, so the
        // bounds required by the low-level slice helper are asserted here.
        debug_assert!(content_start <= segment.start, "segment precedes content");
        debug_assert!(segment.start <= segment.end, "segment range is inverted");
        debug_assert!(segment.end <= input.len(), "segment overruns the input");

        if !*copied {
            // Quote-search bounds prove the prefix is in the input.
            let prefix = &input[content_start..segment.start];
            self.spans.scratch_extend_from_slice(prefix);
            *copied = true;
        }
        let segment = &input[segment];
        self.spans.scratch_extend_from_slice(segment);
    }

    /// Record one field, unless it would breach a width or count limit.
    ///
    /// The accepting path stays straight-line and rare limit breaches are
    /// outlined to a cold helper. `Range::len` is avoided because callers
    /// already guarantee `start <= end`.
    #[inline]
    fn push_span(&mut self, input: &[u8], source: Source, range: Range<usize>, at: usize, quoted: bool) -> Result<(), Error> {
        debug_assert!(
            range.end
                <= match source {
                    Source::Input => input.len(),
                    Source::Scratch => self.spans.scratch_len(),
                },
            "a span must lie within the buffer it points into"
        );
        let pushed = match source {
            Source::Input => self
                .spans
                .try_push_input_bounded(range, quoted, self.limits.max_fields, self.limits.max_field_bytes),
            Source::Scratch => self
                .spans
                .try_push_scratch_bounded(range, quoted, self.limits.max_fields, self.limits.max_field_bytes),
        };
        if pushed {
            return Ok(());
        }
        Err(self.span_limit_error(input, at))
    }

    /// Build the error for a field that breached a limit in [`Self::push_span`].
    #[cold]
    fn span_limit_error(&self, input: &[u8], at: usize) -> Error {
        let kind = if self.spans.len() >= self.limits.max_fields {
            ErrorKind::TooManyFields {
                limit: self.limits.max_fields,
            }
        } else {
            ErrorKind::FieldTooLarge {
                limit: self.limits.max_field_bytes,
            }
        };
        self.error(input, kind, at)
    }
}

impl Engine {
    #[expect(
        clippy::inline_always,
        reason = "Callgrind shows double-digit instruction savings for short and empty fields"
    )]
    #[inline(always)]
    pub(super) fn push_owned_field(&self, input: &[u8], output: &mut RecordStorage, range: Range<usize>, at: usize) -> Result<(), Error> {
        self.push_owned_field_with::<false>(input, output, range, at)
    }

    #[expect(
        clippy::inline_always,
        reason = "the SHORT mode must fold before the structural record loop is emitted"
    )]
    #[inline(always)]
    pub(super) fn push_owned_short_field(
        &self,
        input: &[u8],
        output: &mut RecordStorage,
        range: Range<usize>,
        at: usize,
    ) -> Result<(), Error> {
        self.push_owned_field_with::<true>(input, output, range, at)
    }

    #[expect(
        clippy::inline_always,
        reason = "the SHORT mode must fold before the structural record loop is emitted"
    )]
    #[inline(always)]
    fn push_owned_field_with<const SHORT: bool>(
        &self,
        input: &[u8],
        output: &mut RecordStorage,
        range: Range<usize>,
        at: usize,
    ) -> Result<(), Error> {
        if output.len() == self.limits.max_fields {
            return Err(self.error_for(
                input,
                ErrorKind::TooManyFields {
                    limit: self.limits.max_fields,
                },
                at,
                output.len(),
            ));
        }
        // `Range::len` guards against an inverted range with a checked
        // subtraction; every caller builds `start..end` with `start <= end`,
        // so the guard is pure overhead on the hottest field path.
        debug_assert!(
            range.start <= range.end,
            "inverted field range; the unchecked length arithmetic that follows \
             assumes the parser produced start <= end"
        );
        if range.end - range.start > self.limits.max_field_bytes {
            return Err(self.error_for(
                input,
                ErrorKind::FieldTooLarge {
                    limit: self.limits.max_field_bytes,
                },
                at,
                output.len(),
            ));
        }
        let field = &input[range];
        match Self::owned_write_kind::<SHORT>(field) {
            OwnedWriteKind::Short => output.append_short_field(field),
            OwnedWriteKind::General => output.append_field(field),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_null_marking_preserves_empty_and_mysql_marker_fields() {
        let input = b"value,,\\N";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(engine.spans.begin(input, input.len()));
        for range in [0..5, 6..6, 7..9] {
            assert!(engine.spans.try_push_input_bounded(range, false, usize::MAX, usize::MAX));
        }

        engine.mark_null_spans_cold(input, Nulls::None);

        let fields = engine.spans.resolved(input);
        assert_eq!(
            (0..3).map(|index| fields.get(index)).collect::<Vec<_>>(),
            [Some(b"value".as_slice()), Some(b"".as_slice()), Some(b"\\N".as_slice())]
        );
        assert_eq!((0..3).map(|index| fields.is_null(index)).collect::<Vec<_>>(), [Some(false); 3]);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn an_unsupported_cached_delimiter_declines_without_changing_borrowed_output() {
        let input = b"a:b\n";
        let dialect = Dialect::new(b':', b'"', RecordEnding::Newline, Escape::DoubleQuote).expect("custom delimiter");
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.plain_delimiter = Some(b':');
        engine.spans.begin(input, input.len());
        let parse: fn(&mut Engine, &[u8], usize) -> Option<bool> =
            std::hint::black_box(Engine::try_parse_named_batched_borrowed::<Dynamic>);
        assert_eq!(parse(&mut engine, input, 0), None);
        assert_eq!(engine.location, 0);
        assert_eq!(engine.spans.len(), 0);
        engine.plain_delimiter = Some(b'|');
        assert_eq!(parse(&mut engine, input, 0), None);
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "this coverage test walks many unrelated edge cases in sequence")]
    fn test_borrowed_parser_coverage_paths() {
        let esc_dialect = Dialect {
            escape: Escape::Backslash(b'\\'),
            ..Dialect::default()
        };
        let esc_settings = ParserSettings::unheaded(esc_dialect, Limits::new(100, 2, 10));

        let null_dialect = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };

        // parse_record<Dynamic> with FormatKind::Csv on quoted record
        let csv_q_input = b"\"csv_quoted\",val\n";
        let mut csv_q_engine = Engine::from_config(csv_q_input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        csv_q_engine.spans.begin(csv_q_input, csv_q_input.len());
        csv_q_engine.format_kind = FormatKind::Csv;
        csv_q_engine.parse_record::<Dynamic>(csv_q_input, 0, false).unwrap();

        // Lone trailing escape in unquoted field
        let esc_tail_input = b"a\\,b\n";
        let mut esc_tail_engine = Engine::from_config(esc_tail_input, esc_settings.clone());
        esc_tail_engine.spans.begin(esc_tail_input, esc_tail_input.len());
        esc_tail_engine.parse_record::<Dynamic>(esc_tail_input, 0, false).unwrap();

        // Lone trailing escape at end of input
        let esc_eof_input = b"a\\";
        let mut esc_eof_engine = Engine::from_config(esc_eof_input, esc_settings);
        esc_eof_engine.spans.begin(esc_eof_input, esc_eof_input.len());
        esc_eof_engine.parse_record::<Dynamic>(esc_eof_input, 0, false).unwrap();

        // Invalid backslash escape in quoted field (strict)
        let bad_esc_input = b"\"a\\xb\"\n";
        let mut bad_esc_engine = Engine::from_config(bad_esc_input, ParserSettings::unheaded(esc_dialect, Limits::DEFAULT));
        bad_esc_engine.spans.begin(bad_esc_input, bad_esc_input.len());
        assert!(bad_esc_engine.parse_record::<Dynamic>(bad_esc_input, 0, false).is_err());

        // Backslash at EOF in quoted field
        let eof_bs_input = b"\"a\\";
        let mut eof_bs_engine = Engine::from_config(eof_bs_input, ParserSettings::unheaded(esc_dialect, Limits::DEFAULT));
        eof_bs_engine.spans.begin(eof_bs_input, eof_bs_input.len());
        assert!(eof_bs_engine.parse_record::<Dynamic>(eof_bs_input, 0, false).is_err());

        // MySQL escape at EOF in quoted field
        let mut eof_mysql_engine = Engine::from_config(eof_bs_input, ParserSettings::unheaded(null_dialect, Limits::DEFAULT));
        eof_mysql_engine.spans.begin(eof_bs_input, eof_bs_input.len());
        assert!(eof_mysql_engine.parse_record::<Dynamic>(eof_bs_input, 0, false).is_err());

        // format_kind Tsv & Other in parse_record with Dynamic
        let tsv_input = b"a\t\"b\"\n";
        let mut tsv_settings = ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT);
        tsv_settings.format_tag = FormatTag::Custom;
        let mut tsv_engine = Engine::from_config(tsv_input, tsv_settings);
        tsv_engine.spans.begin(tsv_input, tsv_input.len());
        tsv_engine.format_kind = FormatKind::Tsv;
        tsv_engine.parse_record::<Dynamic>(tsv_input, 0, false).unwrap();

        let other_input = b"a;\"b\"\n";
        let mut other_settings = ParserSettings::unheaded(Dialect::SEMICOLON, Limits::DEFAULT);
        other_settings.format_tag = FormatTag::Custom;
        let mut other_engine = Engine::from_config(other_input, other_settings);
        other_engine.spans.begin(other_input, other_input.len());
        other_engine.format_kind = FormatKind::Other;
        other_engine.parse_record::<Dynamic>(other_input, 0, false).unwrap();

        // push_null_span limit error
        let null_input = b"\\N,\\N\n";
        let null_dialect = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut null_settings = ParserSettings::unheaded(null_dialect, Limits::new(100, 10, 1));
        null_settings.nulls = Nulls::Mysql;
        null_settings.format_tag = FormatTag::Custom;
        let mut null_engine = Engine::from_config(null_input, null_settings);
        null_engine.spans.begin(null_input, null_input.len());
        assert!(null_engine.parse_record::<Dynamic>(null_input, 0, false).is_err());

        // push_span with Source::Scratch limit error
        let esc_input = b"\"a\\\"b\\\"c\"\n";
        let esc_dialect = Dialect {
            escape: Escape::Backslash(b'\\'),
            ..Dialect::default()
        };
        let esc_settings = ParserSettings::unheaded(esc_dialect, Limits::new(100, 2, 10));
        let mut esc_engine = Engine::from_config(esc_input, esc_settings);
        esc_engine.spans.begin(esc_input, esc_input.len());
        assert!(esc_engine.parse_record::<Dynamic>(esc_input, 0, false).is_err());

        // finish_quoted_field with trailing whitespace under Compatible syntax
        let py_input = b"\"a\" \t , \"b\"\n";
        let mut py_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        py_settings.syntax =
            Syntax::Compatible(crate::config::Recovery::NONE.union(crate::config::Recovery::TRAILING_WHITESPACE_AFTER_QUOTE));
        let mut py_engine = Engine::from_config(py_input, py_settings);
        py_engine.spans.begin(py_input, py_input.len());
        py_engine.parse_record::<Dynamic>(py_input, 0, false).unwrap();

        // Quoting disabled in parse_record_fields
        let mut noq_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        noq_settings.syntax = Syntax::Compatible(crate::config::Recovery::NONE.without(crate::config::Recovery::QUOTING));
        noq_settings.format_tag = FormatTag::Custom;
        let mut noq_engine = Engine::from_config(b"\"quoted\"\n", noq_settings);
        noq_engine.spans.begin(b"\"quoted\"\n", 9);
        noq_engine.parse_record::<Dynamic>(b"\"quoted\"\n", 0, false).unwrap();

        #[cfg(any(test, feature = "multibyte"))]
        {
            // general_unquoted_field with multi-byte delimiter and CRLF
            let mb_dialect = Dialect {
                delimiter: b'-',
                delimiter_tail: Tail::of(b"->"),
                record_ending: RecordEnding::CrLf,
                ..Dialect::default()
            };
            let mut mb_engine = Engine::from_config(b"field1->field2\r\n", ParserSettings::unheaded(mb_dialect, Limits::DEFAULT));
            mb_engine.spans.begin(b"field1->field2\r\n", 16);
            mb_engine.parse_record::<Dynamic>(b"field1->field2\r\n", 0, false).unwrap();
        }

        // skip_delimiter_spaces error when record limit exceeded
        let mut space_lim_engine = Engine::from_config(
            b"a,          b\n",
            ParserSettings::unheaded(Dialect::default(), Limits::new(5, 10, 10)),
        );
        space_lim_engine.skip_initial_space = true;
        space_lim_engine.spans.begin(b"a,          b\n", 20);
        assert!(
            space_lim_engine
                .parse_record::<crate::format::Csv>(b"a,          b\n", 0, false)
                .is_err()
        );

        // push_span error at EOF without newline in try_parse_borrowed_plain
        let mut eof_field_lim_engine = Engine::from_config(
            b"toolongfieldwithoutnewline",
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 5, 10)),
        );
        eof_field_lim_engine.spans.begin(b"toolongfieldwithoutnewline", 30);
        assert!(
            eof_field_lim_engine
                .parse_record::<crate::format::Csv>(b"toolongfieldwithoutnewline", 0, false)
                .is_err()
        );

        // general_unquoted_field check_record_limit at delimiter and at record_ending
        let mut gen_rec_delim_lim = Engine::from_config(b"a,b\n", ParserSettings::unheaded(null_dialect, Limits::new(2, 10, 10)));
        gen_rec_delim_lim.spans.begin(b"a,b\n", 10);
        assert!(gen_rec_delim_lim.parse_record::<Dynamic>(b"a,b\n", 0, false).is_err());

        let mut gen_rec_end_lim = Engine::from_config(b"ab\n", ParserSettings::unheaded(null_dialect, Limits::new(2, 10, 10)));
        gen_rec_end_lim.spans.begin(b"ab\n", 10);
        assert!(gen_rec_end_lim.parse_record::<Dynamic>(b"ab\n", 0, false).is_err());

        // check_scratch_limit in doubled quote
        let mut dquote_engine = Engine::from_config(
            b"\"a\"\"b\"\n",
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 10)),
        );
        dquote_engine.spans.begin(b"\"a\"\"b\"\n", 20);
        assert!(dquote_engine.parse_record::<crate::format::Csv>(b"\"a\"\"b\"\n", 0, false).is_err());

        // check_record_limit in unquoted field
        let mut rec_lim_engine = Engine::from_config(b"a,b,c\n", ParserSettings::unheaded(Dialect::default(), Limits::new(3, 10, 10)));
        rec_lim_engine.spans.begin(b"a,b,c\n", 10);
        assert!(rec_lim_engine.parse_record::<crate::format::Csv>(b"a,b,c\n", 0, false).is_err());

        // finish_plain_record error with CRLF validation
        let crlf_dialect = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let mut crlf_engine = Engine::from_config(b"a,b\n", ParserSettings::unheaded(crlf_dialect, Limits::DEFAULT));
        crlf_engine.spans.begin(b"a,b\n", 4);
        assert!(crlf_engine.parse_record::<Dynamic>(b"a,b\n", 0, false).is_err());

        // validate_field_count error on plain record
        let mut exact_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        exact_settings.field_count = FieldCount::Exact(5);
        let mut exact_engine = Engine::from_config(b"a,b\n", exact_settings);
        exact_engine.spans.begin(b"a,b\n", 4);
        assert!(exact_engine.parse_record::<Dynamic>(b"a,b\n", 0, false).is_err());

        // check_record_limit in finish_quoted_field (EOF and CRLF)
        let mut q_eof_engine = Engine::from_config(b"\"quoted\"", ParserSettings::unheaded(Dialect::default(), Limits::new(3, 10, 10)));
        q_eof_engine.spans.begin(b"\"quoted\"", 10);
        assert!(q_eof_engine.parse_record::<Dynamic>(b"\"quoted\"", 0, false).is_err());

        let mut q_crlf_engine = Engine::from_config(
            b"\"quoted\"\r\n",
            ParserSettings::unheaded(Dialect::default(), Limits::new(3, 10, 10)),
        );
        q_crlf_engine.spans.begin(b"\"quoted\"\r\n", 10);
        assert!(q_crlf_engine.parse_record::<Dynamic>(b"\"quoted\"\r\n", 0, false).is_err());

        // Stray \r in general_unquoted_field
        let mut stray_r_engine = Engine::from_config(b"a\rb\r\n", ParserSettings::unheaded(crlf_dialect, Limits::DEFAULT));
        stray_r_engine.spans.begin(b"a\rb\r\n", 6);
        assert!(stray_r_engine.parse_record::<Dynamic>(b"a\rb\r\n", 0, false).is_err());

        // Scratch limit error in backslash and mysql quoted escapes
        let mut esc_bs_engine = Engine::from_config(b"\"a\\\\b\\\\c\"\n", ParserSettings::unheaded(esc_dialect, Limits::new(100, 2, 10)));
        esc_bs_engine.spans.begin(b"\"a\\\\b\\\\c\"\n", 20);
        assert!(esc_bs_engine.parse_record::<Dynamic>(b"\"a\\\\b\\\\c\"\n", 0, false).is_err());

        let mut mysql_q_engine = Engine::from_config(b"\"a\\nb\\nc\"\n", ParserSettings::unheaded(null_dialect, Limits::new(100, 2, 10)));
        mysql_q_engine.spans.begin(b"\"a\\nb\\nc\"\n", 20);
        assert!(mysql_q_engine.parse_record::<Dynamic>(b"\"a\\nb\\nc\"\n", 0, false).is_err());

        // Test parse_record with StaticFormat (Csv) on quoted record (F::OPTIONS.is_some())
        let mut static_engine = Engine::from_config(b"\"quoted\",val\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        static_engine.spans.begin(b"\"quoted\",val\n", 20);
        static_engine
            .parse_record::<crate::format::Csv>(b"\"quoted\",val\n", 0, false)
            .unwrap();

        // Test parse_record with CRLF plain record exercising finish_plain_record
        let mut crlf_plain_engine = Engine::from_config(b"a,b\r\n", ParserSettings::unheaded(crlf_dialect, Limits::DEFAULT));
        crlf_plain_engine.spans.begin(b"a,b\r\n", 5);
        crlf_plain_engine.parse_record::<Dynamic>(b"a,b\r\n", 0, false).unwrap();

        // Test parse_record with MySQL null plain record exercising finish_plain_record and mark_null_spans_cold
        let mut null_plain_engine = Engine::from_config(b"\\N,b\n", ParserSettings::unheaded(null_dialect, Limits::DEFAULT));
        null_plain_engine.spans.begin(b"\\N,b\n", 5);
        null_plain_engine.parse_record::<Dynamic>(b"\\N,b\n", 0, false).unwrap();

        // Test push_owned_field and push_owned_short_field
        let mut store = RecordStorage::new();
        let norm_eng = Engine::from_config(b"abc", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        norm_eng.push_owned_field(b"abc", &mut store, 0..3, 3).unwrap();
        norm_eng.push_owned_short_field(b"abc", &mut store, 0..3, 3).unwrap();
        norm_eng.push_owned_short_field(b"abcd", &mut store, 0..4, 4).unwrap();

        // Limits error on push_owned_field
        let lim_eng = Engine::from_config(b"abcdef", ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 2)));
        for push in [Engine::push_owned_field, Engine::push_owned_short_field] {
            let mut lim_store = RecordStorage::new();
            push(&lim_eng, b"abcdef", &mut lim_store, 0..5, 5).expect_err("field exceeds the byte limit");
            push(&lim_eng, b"a", &mut lim_store, 0..1, 1).unwrap();
            push(&lim_eng, b"b", &mut lim_store, 0..1, 1).unwrap();
            push(&lim_eng, b"c", &mut lim_store, 0..1, 1).expect_err("record exceeds the field limit");
        }

        // skip_initial_space in borrowed parser for CSV and TSV
        let mut sis_csv_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        sis_csv_settings.skip_initial_space = true;
        let mut sis_csv_engine = Engine::from_config(b" a , b \n", sis_csv_settings);
        sis_csv_engine.spans.begin(b" a , b \n", 10);
        sis_csv_engine.parse_record::<crate::format::Csv>(b" a , b \n", 0, false).unwrap();

        let mut sis_tab_settings = ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT);
        sis_tab_settings.skip_initial_space = true;
        let mut sis_tab_engine = Engine::from_config(b" a \t b \n", sis_tab_settings);
        sis_tab_engine.spans.begin(b" a \t b \n", 10);
        sis_tab_engine.parse_record::<crate::format::Tsv>(b" a \t b \n", 0, false).unwrap();

        // Header record with quoted field
        let mut hdr_q_engine = Engine::from_config(
            b"\"quoted_header\",h2\n",
            ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT),
        );
        hdr_q_engine.spans.begin(b"\"quoted_header\",h2\n", 20);
        hdr_q_engine
            .parse_record::<crate::format::Csv>(b"\"quoted_header\",h2\n", 0, true)
            .unwrap();

        // Limits error during skip_delimiter_spaces
        let mut sis_lim_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 10));
        sis_lim_settings.skip_initial_space = true;
        let mut sis_lim_eng = Engine::from_config(b"    a\n", sis_lim_settings);
        sis_lim_eng.spans.begin(b"    a\n", 10);
        assert!(sis_lim_eng.parse_record::<Dynamic>(b"    a\n", 0, false).is_err());

        // Limits error during unquoted field with quote char when quoting is disabled
        let mut quoting_off_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 10));
        quoting_off_settings.syntax =
            crate::config::Syntax::Compatible(crate::config::Recovery::NONE.without(crate::config::Recovery::QUOTING));
        let mut no_q_eng = Engine::from_config(b"\"abcdef\"\n", quoting_off_settings);
        no_q_eng.spans.begin(b"\"abcdef\"\n", 10);
        assert!(no_q_eng.parse_record::<Dynamic>(b"\"abcdef\"\n", 0, false).is_err());

        // Limits errors in general unquoted before CRLF
        let mut tsv_crlf_lim = Engine::from_config(b"abcdef\r\n", ParserSettings::unheaded(Dialect::TSV, Limits::new(100, 2, 10)));
        tsv_crlf_lim.spans.begin(b"abcdef\r\n", 10);
        assert!(tsv_crlf_lim.parse_record::<Dynamic>(b"abcdef\r\n", 0, false).is_err());

        let mut tsv_crlf_rec_lim = Engine::from_config(b"ab\r\n", ParserSettings::unheaded(Dialect::TSV, Limits::new(2, 100, 10)));
        tsv_crlf_rec_lim.spans.begin(b"ab\r\n", 10);
        assert!(tsv_crlf_rec_lim.parse_record::<Dynamic>(b"ab\r\n", 0, false).is_err());

        // Limits error at EOF and CRLF after quote
        let mut q_eof_lim = Engine::from_config(b"\"abc\"", ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 10)));
        q_eof_lim.spans.begin(b"\"abc\"", 10);
        assert!(q_eof_lim.parse_record::<Dynamic>(b"\"abc\"", 0, false).is_err());

        let mut q_crlf_lim = Engine::from_config(
            b"\"abc\"\r\n",
            ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 10)),
        );
        q_crlf_lim.spans.begin(b"\"abc\"\r\n", 10);
        assert!(q_crlf_lim.parse_record::<Dynamic>(b"\"abc\"\r\n", 0, false).is_err());
    }

    fn engine_for(input: &[u8], settings: ParserSettings) -> Engine {
        let mut engine = Engine::from_config(input, settings);
        assert!(engine.spans.begin(input, input.len()));
        engine
    }

    #[test]
    fn a_batched_quoted_record_without_a_final_ending_keeps_its_eof_state() {
        let input = alloc::format!("\"{}\"", "x".repeat(80));
        let input = input.as_bytes();
        let mut engine = engine_for(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        engine.batched_plain = true;
        engine.owned_parser = Some(super::try_parse_default_record::<false>);
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(input, 0), Some(true));
        assert_eq!(fields(&engine, input), [vec![b'x'; 80]]);
        assert_eq!(engine.location, input.len());
        assert!(!engine.terminated);
    }

    fn fields(engine: &Engine, input: &[u8]) -> Vec<Vec<u8>> {
        let spans = engine.spans.resolved(input);
        (0..spans.len()).map(|index| spans.get(index).unwrap().to_vec()).collect()
    }

    fn points_into(field: &[u8], input: &[u8]) -> bool {
        let start = input.as_ptr() as usize;
        let end = start + input.len();
        let field = field.as_ptr() as usize;
        (start..end).contains(&field)
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[test]
    fn default_borrowed_gate_observes_capacity_length_and_record_start() {
        #[cfg(target_arch = "x86_64")]
        if !(crate::search::avx2_available() && crate::search::bmi1_available()) {
            return;
        }
        let mut short = vec![b'a'; 63];
        short[62] = b'\n';
        let mut engine = engine_for(&short, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.spans.reserve(16);
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(&short, 0), Some(true));
        assert_eq!(engine.location, short.len());
        assert_eq!(engine.folded_upto, short.len());
        assert_eq!(fields(&engine, &short), [vec![b'a'; 62]]);
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(&short[..62], 0), None);

        let mut full = vec![b'a'; 64];
        full[63] = b'\n';
        let mut no_capacity = engine_for(&full, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        no_capacity.spans = SpanStorage::with_capacity(0);
        assert!(no_capacity.spans.begin(&full, full.len()));
        assert_eq!(no_capacity.try_parse_batched_borrowed::<b','>(&full, 0), Some(true));
        assert_eq!(no_capacity.location, full.len());
        assert_eq!(no_capacity.borrowed_quotes, 0);
        assert_eq!(no_capacity.folded_upto, full.len());
        assert_eq!(no_capacity.folded_lines, 1);
        assert_eq!(fields(&no_capacity, &full), [vec![b'a'; 63]]);

        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        settings.skip_initial_space = true;
        let mut disabled = engine_for(&full, settings);
        disabled.spans.reserve(16);
        let parse: fn(&mut Engine, &[u8], usize) -> Option<bool> = std::hint::black_box(Engine::try_parse_batched_borrowed::<b','>);
        assert_eq!(parse(&mut disabled, &full, 0), None);

        let prefix = b"skip:";
        let mut prefixed = prefix.to_vec();
        prefixed.extend_from_slice(&full);
        let mut engine = engine_for(&prefixed, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.spans.reserve(16);
        engine.folded_upto = prefix.len();
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(&prefixed, prefix.len()), Some(true));
        assert_eq!(engine.location, prefixed.len());
        assert!(engine.terminated);
        assert_eq!(engine.folded_upto, prefixed.len());
        assert_eq!(engine.folded_lines, 1);
        assert_eq!(fields(&engine, &prefixed), [vec![b'a'; 63]]);

        let mut quoted = vec![b'x'; 64];
        quoted[..6].copy_from_slice(b"\"a\",b\n");
        let mut engine = engine_for(&quoted, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(engine.try_parse_batched_borrowed::<b','>(&quoted, 0), Some(true));
        assert_eq!(engine.location, 6);
        assert!(engine.terminated);
        assert_eq!(fields(&engine, &quoted), [b"a".to_vec(), b"b".to_vec()]);
    }

    #[test]
    fn plain_records_preserve_fields_boundaries_and_borrowed_identity() {
        type Case<'a> = (&'a [u8], &'a [&'a [u8]], usize, bool);

        let cases: &[Case<'_>] = &[
            (b"a\n", &[b"a"], 2, true),
            (b"a,b", &[b"a", b"b"], 3, false),
            (b",\n", &[b"", b""], 2, true),
            (b"a,b\r\n", &[b"a", b"b"], 5, true),
        ];

        for &(input, expected, location, terminated) in cases {
            let mut engine = engine_for(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            engine.parse_record::<Dynamic>(input, 0, false).unwrap();

            assert_eq!(engine.location, location, "{input:?}");
            assert_eq!(engine.terminated, terminated, "{input:?}");
            assert_eq!(
                fields(&engine, input),
                expected.iter().map(|field| field.to_vec()).collect::<Vec<_>>(),
                "{input:?}"
            );
            let spans = engine.spans.resolved(input);
            for index in 0..spans.len() {
                assert!(
                    points_into(spans.get(index).unwrap(), input),
                    "plain field {index} in {input:?} must borrow the input"
                );
            }
        }
    }

    #[test]
    fn general_unquoted_parsing_decodes_escapes_nulls_and_crlf() {
        let mysql = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut settings = ParserSettings::unheaded(mysql, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        settings.format_tag = FormatTag::Custom;
        let input = b"a\\,b,\\N,x\\t\n";
        let mut engine = engine_for(input, settings.clone());
        engine.parse_record::<Dynamic>(input, 0, false).unwrap();
        assert_eq!(engine.location, input.len());
        assert!(engine.terminated);
        assert_eq!(fields(&engine, input), [b"a,b".to_vec(), Vec::new(), b"x\t".to_vec()]);
        let spans = engine.spans.resolved(input);
        assert!(!points_into(spans.get(0).unwrap(), input));
        assert_eq!(spans.is_null(0), Some(false));
        assert_eq!(spans.is_null(1), Some(true));
        assert_eq!(spans.is_null(2), Some(false));

        let mut header = engine_for(b"\\N\n", settings);
        header.parse_record::<Dynamic>(b"\\N\n", 0, true).unwrap();
        assert_eq!(fields(&header, b"\\N\n"), [b"N".to_vec()]);
        assert_eq!(header.spans.resolved(b"\\N\n").is_null(0), Some(false));

        let crlf = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        for (input, expected, offset, field) in [
            (b"a\rb\r\n".as_slice(), ErrorKind::InvalidRecordEnding(b'\r'), 1, 0),
            (b"a,b\n".as_slice(), ErrorKind::InvalidRecordEnding(b'\n'), 3, 1),
        ] {
            let mut engine = engine_for(input, ParserSettings::unheaded(crlf, Limits::DEFAULT));
            let error = engine.parse_record::<Dynamic>(input, 0, false).unwrap_err();
            assert_eq!(error.kind(), expected);
            assert_eq!(error.location().byte, offset);
            assert_eq!(error.location().field, field);
        }

        let input = b"a,b\r\n";
        let mut engine = engine_for(input, ParserSettings::unheaded(crlf, Limits::DEFAULT));
        engine.parse_record::<Dynamic>(input, 0, false).unwrap();
        assert_eq!(fields(&engine, input), [b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(engine.location, input.len());
        assert!(engine.terminated);
    }

    #[test]
    fn quoted_fields_cover_borrowing_decoding_boundaries_and_errors() {
        let cases = [
            (Dialect::default(), b"\"alpha\",z\n".as_slice(), b"alpha".as_slice(), true),
            (Dialect::default(), b"\"a\"\"b\",z\n".as_slice(), b"a\"b".as_slice(), false),
            (
                Dialect {
                    escape: Escape::Backslash(b'\\'),
                    ..Dialect::default()
                },
                b"\"a\\\"b\",z\n".as_slice(),
                b"a\"b".as_slice(),
                false,
            ),
            (
                Dialect {
                    escape: Escape::Mysql,
                    ..Dialect::default()
                },
                b"\"a\\nb\",z\n".as_slice(),
                b"a\nb".as_slice(),
                false,
            ),
        ];

        for (dialect, input, expected, borrowed) in cases {
            let mut engine = engine_for(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
            engine.parse_record::<Dynamic>(input, 0, false).unwrap();
            let spans = engine.spans.resolved(input);
            assert_eq!(spans.get(0), Some(expected));
            assert_eq!(spans.get(1), Some(b"z".as_slice()));
            assert_eq!(points_into(spans.get(0).unwrap(), input), borrowed);
            assert_eq!(engine.location, input.len());
            assert!(engine.terminated);
        }

        let strict_backslash = Dialect {
            escape: Escape::Backslash(b'\\'),
            ..Dialect::default()
        };
        let errors = [
            (
                Dialect::default(),
                b"\"unterminated".as_slice(),
                ErrorKind::UnterminatedQuotedField,
                13,
                0,
            ),
            (strict_backslash, b"\"a\\".as_slice(), ErrorKind::InvalidEscape(b'\\'), 2, 0),
            (strict_backslash, b"\"a\\x\"".as_slice(), ErrorKind::InvalidEscape(b'x'), 3, 0),
            (
                Dialect::default(),
                b"\"a\"x".as_slice(),
                ErrorKind::UnexpectedByteAfterQuote(b'x'),
                3,
                1,
            ),
        ];

        for (dialect, input, expected, offset, field) in errors {
            let mut engine = engine_for(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
            let error = engine.parse_record::<Dynamic>(input, 0, false).unwrap_err();
            assert_eq!(error.kind(), expected, "{input:?}");
            assert_eq!(error.location().byte, offset, "{input:?}");
            assert_eq!(error.location().field, field, "{input:?}");
        }
    }

    #[test]
    fn post_quote_whitespace_and_owned_short_writes_are_bounded() {
        let input = b"\"a\" \t,b\n";
        let strict = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        let mut engine = engine_for(input, strict);
        let error = engine.parse_record::<Dynamic>(input, 0, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b' '));
        assert_eq!(error.location().byte, 3);

        let mut compatible = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        compatible.syntax =
            Syntax::Compatible(crate::config::Recovery::default().union(crate::config::Recovery::TRAILING_WHITESPACE_AFTER_QUOTE));
        let mut engine = engine_for(input, compatible);
        assert_eq!(engine.skip_compatible_post_quote_whitespace::<Dynamic>(input, 3), 5);
        engine.parse_record::<Dynamic>(input, 0, false).unwrap();
        assert_eq!(fields(&engine, input), [b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(engine.location, input.len());

        let input = b"012345";
        let engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        for len in 0..=5 {
            let mut output = RecordStorage::new();
            engine.push_owned_short_field(input, &mut output, 0..len, len).unwrap();
            assert_eq!(output.len(), 1);
            assert_eq!(output.get(0), Some(&input[..len]));
            assert_eq!(output.bytes_len(), len);
        }
    }

    #[cfg(any(test, feature = "multibyte"))]
    #[test]
    fn multibyte_separator_tails_confirm_complete_boundaries_only() {
        let dialect = Dialect {
            delimiter: b'-',
            delimiter_tail: Tail::of(b"->"),
            record_ending: RecordEnding::Byte(b'!'),
            ending_tail: Tail::of(b"!!"),
            ..Dialect::default()
        };
        let settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);

        let input = b"a-b->\"c-d\"!!ignored";
        let mut engine = engine_for(input, settings.clone());
        engine.parse_record::<Dynamic>(input, 0, false).unwrap();
        assert_eq!(fields(&engine, input), [b"a-b".to_vec(), b"c-d".to_vec()]);
        assert_eq!(engine.location, 12);
        assert!(engine.terminated);

        for (input, expected) in [
            (b"a->b!".as_slice(), [b"a".as_slice(), b"b!".as_slice()].as_slice()),
            (b"a-".as_slice(), [b"a-".as_slice()].as_slice()),
        ] {
            let mut engine = engine_for(input, settings.clone());
            engine.parse_record::<Dynamic>(input, 0, false).unwrap();
            assert_eq!(
                fields(&engine, input),
                expected.iter().map(|field| field.to_vec()).collect::<Vec<_>>()
            );
            assert_eq!(engine.location, input.len());
            assert!(!engine.terminated);
        }
    }

    fn quoted_config(dialect: Dialect, permits_trailing_ws: bool) -> QuotedFieldConfig {
        QuotedFieldConfig {
            escape: dialect.escape,
            quote: dialect.quote,
            delimiter: dialect.delimiter,
            delimiter_tail: dialect.delimiter_tail(),
            terminator: dialect.record_ending.byte(),
            ending_tail: dialect.ending_tail(),
            record_ending: dialect.record_ending,
            permits_any_backslash: false,
            permits_trailing_ws,
        }
    }

    #[test]
    fn borrowed_path_selection_helpers_have_exact_boundaries() {
        let input = vec![b'x'; 80];
        assert!(Engine::default_plain_borrowed_candidate(&input[..64], 0));
        assert!(!Engine::default_plain_borrowed_candidate(&input[..63], 0));
        assert!(Engine::default_plain_borrowed_candidate(&input[..69], 5));
        assert!(!Engine::default_plain_borrowed_candidate(&input[..68], 5));

        assert_eq!(Engine::default_quoted_probe(&input[..63], 0), None);
        let probe = Engine::default_quoted_probe(&input, 5).unwrap();
        assert_eq!(probe.len(), DEFAULT_BORROWED_PROBE);
        assert_eq!(probe.as_ptr(), input[5..].as_ptr());
        assert_eq!(Engine::default_quoted_probe(&input, 16).unwrap().len(), DEFAULT_BORROWED_PROBE);
        assert_eq!(Engine::default_quoted_probe(&input, 17), None);

        let default = Engine::from_config(b"\"x\"\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(default.plain_record_candidate::<Dynamic>(b'"'));
        assert!(default.plain_record_candidate::<Dynamic>(b'x'));
        let colon = Dialect {
            delimiter: b':',
            ..Dialect::default()
        };
        let colon = Engine::from_config(b"\"x\"\n", ParserSettings::unheaded(colon, Limits::DEFAULT));
        assert!(!colon.plain_record_candidate::<Dynamic>(b'"'));
        assert!(colon.plain_record_candidate::<Dynamic>(b'x'));
        assert_eq!(default.plain_finish_kind::<Dynamic>(), PlainFinishKind::None);

        let mut no_quotes = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        no_quotes.syntax = Syntax::Compatible(crate::config::Recovery::NONE.without(crate::config::Recovery::QUOTING));
        let engine = Engine::from_config(b"\"x\"\n", no_quotes);
        assert!(engine.plain_record_candidate::<Dynamic>(b'"'));

        let mysql = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut settings = ParserSettings::unheaded(mysql, Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        settings.format_tag = FormatTag::Custom;
        let engine = Engine::from_config(b"\\N\n", settings);
        assert_eq!(engine.plain_finish_kind::<Dynamic>(), PlainFinishKind::Required);

        let limited = Engine::from_config(&input, ParserSettings::unheaded(Dialect::default(), Limits::new(5, 100, 100)));
        assert_eq!(limited.borrowed_scan_end(80, 2), 8);
        assert_eq!(limited.borrowed_scan_end(5, 2), 5);

        for (short, len, expected) in [
            (false, 0, false),
            (false, 3, false),
            (true, 0, true),
            (true, 2, true),
            (true, 3, true),
            (true, 4, false),
        ] {
            let field = vec![b'x'; len];
            let actual = if short {
                Engine::owned_write_kind::<true>(&field)
            } else {
                Engine::owned_write_kind::<false>(&field)
            };
            assert_eq!(
                actual,
                if expected { OwnedWriteKind::Short } else { OwnedWriteKind::General },
                "short={short}, len={len}"
            );
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[test]
    fn optimized_plain_parser_advances_without_marking_an_internal_boundary() {
        #[cfg(target_arch = "x86_64")]
        if !(crate::search::avx2_available() && crate::search::bmi1_available()) {
            return;
        }
        let mut input = vec![b'x'; 64];
        input[..2].copy_from_slice(b"a\n");
        let mut engine = engine_for(&input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));

        assert_eq!(engine.try_parse_batched_borrowed::<b','>(&input, 0), Some(true));
        assert_eq!(engine.location, 2);
        assert!(!engine.terminated);
        assert_eq!(fields(&engine, &input), [b"a".to_vec()]);
    }

    #[test]
    fn prefixed_records_keep_all_absolute_offsets_and_fold_boundaries() {
        let input = b"skip:a,b\nrest";
        let start = 5;
        let mut engine = engine_for(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.location = start;
        engine.folded_upto = start;
        engine.parse_record::<Dynamic>(input, start, false).unwrap();
        assert_eq!(fields(&engine, input), [b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(engine.location, 9);
        assert_eq!(engine.folded_upto, 9);
        assert_eq!(engine.folded_lines, 1);

        let quoted = b"skip:\"a\"\"b\",z\n";
        let mut engine = engine_for(
            quoted,
            ParserSettings::unheaded(
                Dialect {
                    delimiter: b';',
                    ..Dialect::default()
                },
                Limits::DEFAULT,
            ),
        );
        engine.location = start;
        let error = engine.parse_record::<Dynamic>(quoted, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b','));
        assert_eq!(error.location().byte, 11);
        assert_eq!(error.location().field, 1);
    }

    #[test]
    fn plain_kernel_quote_and_crlf_decisions_are_directly_observable() {
        let input = b"a\"b\n";
        let mut strict = engine_for(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert!(!strict.try_parse_borrowed_plain::<Dynamic>(input, 0).unwrap());
        assert_eq!(strict.spans.len(), 0);

        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        settings.syntax = Syntax::Compatible(crate::config::Recovery::NONE.union(crate::config::Recovery::UNQUOTED_QUOTES));
        settings.format_tag = FormatTag::Custom;
        let mut compatible = engine_for(input, settings);
        assert!(compatible.try_parse_borrowed_plain::<Dynamic>(input, 0).unwrap());
        assert_eq!(fields(&compatible, input), [b"a\"b".to_vec()]);

        let input = b"a\rb";
        let crlf = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let mut engine = engine_for(input, ParserSettings::unheaded(crlf, Limits::DEFAULT));
        assert!(engine.spans.try_push_input_bounded(0..1, false, 4, 10));
        assert!(engine.spans.try_push_input_bounded(1..3, false, 4, 10));
        engine.location = input.len();
        let error = engine.validate_crlf(input, 0).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidRecordEnding(b'\r'));
        assert_eq!(error.location().byte, 1);
        assert_eq!(error.location().field, 1);

        let empty = b"";
        let engine = engine_for(empty, ParserSettings::unheaded(crlf, Limits::DEFAULT));
        engine.validate_crlf(empty, 0).unwrap();
    }

    #[test]
    fn general_parser_preserves_prefixed_escapes_nulls_and_style() {
        let start = 5;
        let mysql = Dialect {
            escape: Escape::Mysql,
            ..Dialect::default()
        };
        let mut mysql_settings = ParserSettings::unheaded(mysql, Limits::DEFAULT);
        mysql_settings.nulls = Nulls::Mysql;
        mysql_settings.format_tag = FormatTag::Custom;
        let input = b"skip:a\\,b,\\N,x\\t\n";
        let mut engine = engine_for(input, mysql_settings.clone());
        engine.location = start;
        engine.parse_record::<Dynamic>(input, start, false).unwrap();
        assert_eq!(fields(&engine, input), [b"a,b".to_vec(), Vec::new(), b"x\t".to_vec()]);
        assert_eq!(engine.location, input.len());
        assert!(engine.terminated);
        let spans = engine.spans.resolved(input);
        assert_eq!(spans.is_null(1), Some(true));

        let postgres_input = b",x\n";
        let mut postgres_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        postgres_settings.nulls = Nulls::PostgresCsv;
        postgres_settings.format_tag = FormatTag::Custom;
        let mut postgres = engine_for(postgres_input, postgres_settings.clone());
        postgres.parse_record::<Dynamic>(postgres_input, 0, false).unwrap();
        assert_eq!(postgres.spans.resolved(postgres_input).is_null(0), Some(true));
        let mut header = engine_for(postgres_input, postgres_settings);
        header.parse_record::<Dynamic>(postgres_input, 0, true).unwrap();
        assert_eq!(header.spans.resolved(postgres_input).is_null(0), Some(false));

        let escaped = b"a\\nb\n";
        let mut unquoted_settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Unquoted(b'\\'),
                ..Dialect::default()
            },
            Limits::DEFAULT,
        );
        unquoted_settings.format_tag = FormatTag::Custom;
        let mut unquoted = engine_for(escaped, unquoted_settings);
        unquoted.parse_record::<Dynamic>(escaped, 0, false).unwrap();
        assert_eq!(fields(&unquoted, escaped), [b"anb".to_vec()]);

        let mut mysql = engine_for(escaped, mysql_settings);
        mysql.parse_record::<Dynamic>(escaped, 0, false).unwrap();
        assert_eq!(fields(&mysql, escaped), [b"a\nb".to_vec()]);
    }

    #[test]
    fn quoted_runtime_exposes_copy_ranges_and_finish_states() {
        let input = b"xx\"a\\\"b\";z\n";
        let dialect = Dialect {
            delimiter: b';',
            escape: Escape::Backslash(b'\\'),
            ..Dialect::default()
        };
        let mut engine = engine_for(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.location = 2;
        assert!(!engine.parse_quoted_field_runtime(input, 2, quoted_config(dialect, false)).unwrap());
        assert_eq!(engine.location, 9);
        assert_eq!(fields(&engine, input), [b"a\"b".to_vec()]);
        assert_eq!(engine.spans.scratch_len(), 3);

        let borrowed_input = b"\"alpha\";z\n";
        let borrowed_dialect = Dialect {
            delimiter: b';',
            ..Dialect::default()
        };
        let mut borrowed = engine_for(borrowed_input, ParserSettings::unheaded(borrowed_dialect, Limits::DEFAULT));
        borrowed.parse_record::<Dynamic>(borrowed_input, 0, false).unwrap();
        assert_eq!(borrowed.spans.scratch_len(), 0);
        assert!(points_into(borrowed.spans.resolved(borrowed_input).get(0).unwrap(), borrowed_input));

        let segment_input = b"xxabcdef";
        let mut segment = engine_for(segment_input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut copied = false;
        segment.copy_segment(segment_input, &mut copied, 2, 4..6);
        assert!(copied);
        assert_eq!(segment.spans.scratch_len(), 4);
        assert!(segment.spans.try_push_scratch_bounded(0..4, false, 1, 4));
        assert_eq!(segment.spans.resolved(segment_input).get(0), Some(b"abcd".as_slice()));

        for (input, after_quote, expected_end, terminated, record_end) in [
            (b"xx".as_slice(), 2, 2, false, true),
            (b"xx,z".as_slice(), 2, 3, false, false),
            (b"xx\n".as_slice(), 2, 3, true, true),
            (b"xx\r\n".as_slice(), 2, 4, true, true),
        ] {
            let mut engine = engine_for(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            let actual = engine
                .finish_quoted_field_runtime(input, 0, after_quote, quoted_config(Dialect::default(), false))
                .unwrap();
            assert_eq!(actual, record_end, "{input:?}");
            assert_eq!(engine.location, expected_end, "{input:?}");
            assert_eq!(engine.terminated, terminated, "{input:?}");
        }
    }

    #[test]
    fn third_round_probe_candidate_and_scan_boundaries_are_exact() {
        let input = vec![b'x'; DEFAULT_BORROWED_PROBE + 5];
        assert!(Engine::default_plain_borrowed_candidate(&input[..DEFAULT_BORROWED_PROBE], 0));
        assert!(!Engine::default_plain_borrowed_candidate(&input[..DEFAULT_BORROWED_PROBE - 1], 0));
        assert_eq!(
            Engine::default_quoted_probe(&input, 5).unwrap(),
            &input[5..5 + DEFAULT_BORROWED_PROBE]
        );

        let whole = Engine::from_config(
            &input,
            ParserSettings::unheaded(Dialect::default(), Limits::new(input.len(), 100, 100)),
        );
        assert_eq!(whole.borrowed_scan_end(input.len(), 5), input.len());

        let limited = Engine::from_config(&input, ParserSettings::unheaded(Dialect::default(), Limits::new(10, 100, 100)));
        assert_eq!(limited.borrowed_scan_end(input.len(), 5), 16);
    }

    #[test]
    fn third_round_prefixed_tsv_dispatch_and_space_limit_use_record_start() {
        let tsv_input = b"xx\"a\"\tb\n";
        let start = 2;
        let mut tsv = engine_for(tsv_input, ParserSettings::unheaded(Dialect::TSV, Limits::new(5, 100, 100)));
        tsv.location = start;
        let error = tsv.parse_record::<Dynamic>(tsv_input, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 5 });
        assert_eq!(error.location().byte, tsv_input.len());

        let spaced_input = b"xxa,  b\n";
        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 100));
        settings.skip_initial_space = true;
        settings.format_tag = FormatTag::Custom;
        let mut spaced = engine_for(spaced_input, settings);
        spaced.location = start;
        let error = spaced.parse_record_fields::<Dynamic>(spaced_input, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 3 });
        assert_eq!(error.location().byte, 6);
        assert_eq!(error.location().field, 1);
    }

    #[test]
    fn third_round_plain_escape_scan_excludes_the_terminator() {
        let input = b"xxa\n";
        let start = 2;
        let mut settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Unquoted(b'\n'),
                ..Dialect::default()
            },
            Limits::DEFAULT,
        );
        settings.format_tag = FormatTag::Custom;
        let mut engine = engine_for(input, settings);
        engine.location = start;

        assert!(engine.try_parse_borrowed_plain::<Dynamic>(input, start).unwrap());
        assert_eq!(fields(&engine, input), [b"a".to_vec()]);
        assert_eq!(engine.location, input.len());
        assert!(engine.terminated);
    }

    #[test]
    fn final_plain_eof_dispatch_null_and_crlf_values_are_exact() {
        let prefixed = b"xxa\n";
        let start = 2;
        let mut runtime = engine_for(prefixed, ParserSettings::unheaded(Dialect::default(), Limits::new(1, 100, 100)));
        runtime.location = start;
        let error = runtime.parse_record_fields::<Dynamic>(prefixed, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 1 });
        assert_eq!(error.location().byte, prefixed.len());

        let eof = b"xxabc";
        let mut limited = engine_for(eof, ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 100)));
        limited.location = start;
        let error = limited.try_parse_borrowed_plain::<Dynamic>(eof, start).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 2 });
        assert_eq!(error.location().byte, eof.len());

        let mut folded = engine_for(eof, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        folded.location = start;
        folded.folded_upto = start;
        assert!(folded.try_parse_borrowed_plain::<Dynamic>(eof, start).unwrap());
        assert_eq!(folded.folded_upto, eof.len());
        assert_eq!(folded.folded_lines, 0);

        let empty = b"";
        let mut null_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        null_settings.nulls = Nulls::PostgresCsv;
        null_settings.format_tag = FormatTag::Custom;
        let mut header = engine_for(empty, null_settings);
        assert!(header.spans.try_push_input_bounded(0..0, false, 1, 0));
        header.mark_null_spans::<Dynamic>(empty, true);
        assert_eq!(header.spans.resolved(empty).is_null(0), Some(false));

        let cr = b"\r";
        let mut crlf = engine_for(
            cr,
            ParserSettings::unheaded(
                Dialect {
                    record_ending: RecordEnding::CrLf,
                    ..Dialect::default()
                },
                Limits::DEFAULT,
            ),
        );
        crlf.location = 1;
        let error = crlf.validate_crlf(cr, 0).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidRecordEnding(b'\r'));
        assert_eq!(error.location().field, 0);

        let default = engine_for(b"a\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(default.plain_finish_kind::<Dynamic>(), PlainFinishKind::None);
    }

    #[test]
    fn final_runtime_unquoted_bounds_offsets_and_flags_are_exact() {
        let start = 2;
        let long = b"xxabcd";
        let mut scan_bound = engine_for(long, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 100)));
        scan_bound.location = start;
        let error = scan_bound
            .parse_unquoted_field_runtime(long, start, b',', b'"', b'\n', true, false, true)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let eof = b"xxabc";
        let mut checked = engine_for(eof, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 0)));
        checked.location = start;
        let error = checked
            .parse_unquoted_field_runtime(eof, start, b',', b'"', b'\n', true, false, true)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });

        let plain = b"xxab";
        let mut flags = engine_for(plain, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        flags.location = start;
        assert!(
            flags
                .parse_unquoted_field_runtime(plain, start, b',', b'"', b'\n', true, false, true)
                .unwrap()
        );
        assert!(!flags.spans.iter().next().unwrap().is_quoted());

        let delimiter = b"xxabc,";
        let mut offset = engine_for(delimiter, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 100)));
        offset.location = start;
        let error = offset
            .parse_unquoted_field_runtime(delimiter, start, b',', b'"', b'\n', true, false, true)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let split = b"xxa,b";
        let mut terminated = engine_for(split, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        terminated.location = start;
        assert!(
            !terminated
                .parse_unquoted_field_runtime(split, start, b',', b'"', b'\n', true, false, true)
                .unwrap()
        );
        assert!(!terminated.terminated);
        assert_eq!(terminated.unquoted_parser_kind::<Dynamic>(), UnquotedParserKind::Runtime);
    }

    #[test]
    fn final_general_dispatch_scan_bounds_and_quote_policy_are_exact() {
        let start = 2;
        let input = b"xxa\n";

        let mut mysql_settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Mysql,
                ..Dialect::default()
            },
            Limits::new(1, 100, 100),
        );
        mysql_settings.format_tag = FormatTag::Custom;
        let mut extra = engine_for(input, mysql_settings);
        extra.location = start;
        let error = extra.parse_general_unquoted_field(input, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 1 });
        assert_eq!(error.location().byte, input.len());
        assert_eq!(extra.unquoted_parser_kind::<Dynamic>(), UnquotedParserKind::General);

        let mut postgres_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(1, 100, 100));
        postgres_settings.nulls = Nulls::PostgresCsv;
        postgres_settings.format_tag = FormatTag::Custom;
        let mut no_extra = engine_for(input, postgres_settings.clone());
        no_extra.location = start;
        let error = no_extra.parse_general_unquoted_field(input, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 1 });
        assert_eq!(error.location().byte, input.len());

        let quote = b"xxa\"b\n";
        let mut quote_settings = postgres_settings;
        quote_settings.limits = Limits::DEFAULT;
        let mut strict = engine_for(quote, quote_settings);
        strict.location = start;
        let error = strict.general_unquoted_field::<false>(quote, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
        assert_eq!(error.location().byte, 3);

        let record_bound = b"xxabcdef";
        let mut record = engine_for(record_bound, ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 100)));
        record.location = start;
        let error = record.general_unquoted_field::<false>(record_bound, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let mut field = engine_for(record_bound, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 100)));
        field.location = start;
        let error = field.general_unquoted_field::<false>(record_bound, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let eof = b"xxabc";
        let mut checked_record = engine_for(eof, ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 100)));
        checked_record.location = start;
        let error = checked_record.general_unquoted_field::<false>(eof, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 2 });

        let mut checked_field = engine_for(eof, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 0)));
        checked_field.location = start;
        let error = checked_field.general_unquoted_field::<false>(eof, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });

        assert_eq!(Engine::resume_after_unquoted_escape(b"a\\b", 1), 3);
        assert_eq!(Engine::resume_after_unquoted_escape(b"a\\", 1), 2);
    }

    #[test]
    fn final_general_special_bytes_use_exact_offsets_and_record_extents() {
        let start = 2;

        let crlf_field = b"xxabc\r\n";
        let crlf = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let mut field = engine_for(crlf_field, ParserSettings::unheaded(crlf, Limits::new(100, 2, 100)));
        field.location = start;
        let error = field.general_unquoted_field::<true>(crlf_field, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let crlf_record = b"xxa\r\n";
        let mut record = engine_for(crlf_record, ParserSettings::unheaded(crlf, Limits::new(2, 100, 100)));
        record.location = start;
        let error = record.general_unquoted_field::<true>(crlf_record, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 2 });
        assert_eq!(error.location().byte, crlf_record.len());

        let mut record_exact = engine_for(crlf_record, ParserSettings::unheaded(crlf, Limits::new(3, 100, 100)));
        record_exact.location = start;
        assert!(record_exact.general_unquoted_field::<true>(crlf_record, start, false).unwrap());

        let terminated_field = b"xxabc\n";
        let mut field = engine_for(
            terminated_field,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 100)),
        );
        field.location = start;
        let error = field.general_unquoted_field::<false>(terminated_field, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let terminated_record = b"xxa\n";
        let mut record = engine_for(
            terminated_record,
            ParserSettings::unheaded(Dialect::default(), Limits::new(1, 100, 100)),
        );
        record.location = start;
        let error = record.general_unquoted_field::<false>(terminated_record, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 1 });
        assert_eq!(error.location().byte, terminated_record.len());

        let mut record_exact = engine_for(
            terminated_record,
            ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 100)),
        );
        record_exact.location = start;
        assert!(
            record_exact
                .general_unquoted_field::<false>(terminated_record, start, false)
                .unwrap()
        );

        let delimiter_field = b"xxabc,";
        let mut field = engine_for(
            delimiter_field,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 100)),
        );
        field.location = start;
        let error = field.general_unquoted_field::<false>(delimiter_field, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let delimiter_record = b"xxa,b";
        let mut record = engine_for(
            delimiter_record,
            ParserSettings::unheaded(Dialect::default(), Limits::new(1, 100, 100)),
        );
        record.location = start;
        let error = record.general_unquoted_field::<false>(delimiter_record, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 1 });
        assert_eq!(error.location().byte, 4);

        let mut record_exact = engine_for(
            delimiter_record,
            ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 100)),
        );
        record_exact.location = start;
        assert!(
            !record_exact
                .general_unquoted_field::<false>(delimiter_record, start, false)
                .unwrap()
        );
        assert_eq!(record_exact.location, 4);

        #[cfg(any(test, feature = "multibyte"))]
        {
            let ending = Dialect {
                record_ending: RecordEnding::Byte(b'!'),
                ending_tail: Tail::of(b"!XY"),
                ..Dialect::default()
            };
            let input = b"a!!XY";
            let mut engine = engine_for(input, ParserSettings::unheaded(ending, Limits::DEFAULT));
            assert!(engine.general_unquoted_field::<false>(input, 0, false).unwrap());
            assert_eq!(fields(&engine, input), [b"a!".to_vec()]);
            assert_eq!(engine.location, input.len());

            let delimiter = Dialect {
                delimiter: b'-',
                delimiter_tail: Tail::of(b"-XY"),
                ..Dialect::default()
            };
            let input = b"a--XYb\n";
            let mut engine = engine_for(input, ParserSettings::unheaded(delimiter, Limits::DEFAULT));
            engine.parse_record::<Dynamic>(input, 0, false).unwrap();
            assert_eq!(fields(&engine, input), [b"a-".to_vec(), b"b".to_vec()]);
            assert_eq!(engine.location, input.len());
        }
    }

    #[test]
    fn final_general_span_null_escape_and_limit_offsets_are_exact() {
        let mysql_input = b"xx\\N";
        let mut mysql_settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Mysql,
                ..Dialect::default()
            },
            Limits::new(100, 100, 0),
        );
        mysql_settings.nulls = Nulls::Mysql;
        mysql_settings.format_tag = FormatTag::Custom;
        let mut mysql = engine_for(mysql_input, mysql_settings);
        let error = mysql
            .push_general_unquoted_span(mysql_input, 2, 4, 4, false, Some(2), false)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 4);

        let empty = b"xx";
        let mut postgres_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 0));
        postgres_settings.nulls = Nulls::PostgresCsv;
        postgres_settings.format_tag = FormatTag::Custom;
        let mut postgres = engine_for(empty, postgres_settings);
        let error = postgres.push_general_unquoted_span(empty, 2, 2, 2, false, None, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 2);

        let mut postgres_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 1));
        postgres_settings.nulls = Nulls::PostgresCsv;
        postgres_settings.format_tag = FormatTag::Custom;
        let mut postgres = engine_for(empty, postgres_settings);
        postgres.push_general_unquoted_span(empty, 2, 2, 2, false, None, false).unwrap();
        assert_eq!(postgres.spans.resolved(empty).is_null(0), Some(true));
        assert_eq!(postgres.spans.iter().next().unwrap().range(), 2..2);

        let escaped = b"xxa\\b";
        let mut escape_settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Unquoted(b'\\'),
                ..Dialect::default()
            },
            Limits::new(100, 1, 100),
        );
        escape_settings.format_tag = FormatTag::Custom;
        let mut scratch_limit = engine_for(escaped, escape_settings);
        let error = scratch_limit
            .push_general_unquoted_span(escaped, 2, 5, 5, false, Some(3), false)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 1 });
        assert_eq!(error.location().byte, 5);

        let mut escape_settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Unquoted(b'\\'),
                ..Dialect::default()
            },
            Limits::new(100, 100, 0),
        );
        escape_settings.format_tag = FormatTag::Custom;
        let mut span_limit = engine_for(escaped, escape_settings);
        let error = span_limit
            .push_general_unquoted_span(escaped, 2, 5, 5, false, Some(3), false)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 5);

        let mut escape_settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Unquoted(b'\\'),
                ..Dialect::default()
            },
            Limits::DEFAULT,
        );
        escape_settings.format_tag = FormatTag::Custom;
        let mut escaped_ok = engine_for(escaped, escape_settings);
        escaped_ok
            .push_general_unquoted_span(escaped, 2, 5, 5, false, Some(3), false)
            .unwrap();
        assert_eq!(fields(&escaped_ok, escaped), [b"ab".to_vec()]);
        assert!(!escaped_ok.spans.iter().next().unwrap().is_quoted());

        let plain = b"xxabc";
        let mut plain_limit = engine_for(plain, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 100)));
        let error = plain_limit
            .push_general_unquoted_span(plain, 2, 5, 5, false, None, false)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
        assert_eq!(error.location().byte, 5);

        let mut null_limit = engine_for(empty, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 0)));
        let error = null_limit.push_null_span(empty, 1, 2).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 2);

        let mut null_ok = engine_for(empty, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 1)));
        null_ok.push_null_span(empty, 1, 2).unwrap();
        assert_eq!(null_ok.spans.iter().next().unwrap().range(), 1..1);
    }

    #[test]
    fn final_quoted_scan_scratch_span_and_record_offsets_are_exact() {
        let start = 2;
        let prefixed = b"xx\"abc";
        let mut record_bound = engine_for(prefixed, ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 100)));
        record_bound.location = start;
        let error = record_bound
            .parse_quoted_field_runtime(prefixed, start, quoted_config(Dialect::default(), false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 3 });
        assert_eq!(error.location().byte, prefixed.len());

        let unterminated = b"\"abc";
        let mut content_bound = engine_for(unterminated, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 3, 100)));
        let error = content_bound
            .parse_quoted_field_runtime(unterminated, 0, quoted_config(Dialect::default(), false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(error.location().byte, unterminated.len());

        let doubled = b"\"a\"\"b\"";
        let mut doubled_limit = engine_for(doubled, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 1, 100)));
        let error = doubled_limit
            .parse_quoted_field_runtime(doubled, 0, quoted_config(Dialect::default(), false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 1 });
        assert_eq!(error.location().byte, 2);

        let backslash_dialect = Dialect {
            escape: Escape::Backslash(b'\\'),
            ..Dialect::default()
        };
        let escaped = b"\"a\\\"b\"";
        let mut backslash_limit = engine_for(escaped, ParserSettings::unheaded(backslash_dialect, Limits::new(100, 1, 100)));
        let error = backslash_limit
            .parse_quoted_field_runtime(escaped, 0, quoted_config(backslash_dialect, false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 1 });
        assert_eq!(error.location().byte, 2);

        let unquoted_dialect = Dialect {
            escape: Escape::Unquoted(b'\\'),
            ..Dialect::default()
        };
        let escaped_text = b"\"a\\n\"";
        let mut unquoted = engine_for(escaped_text, ParserSettings::unheaded(unquoted_dialect, Limits::DEFAULT));
        assert!(
            unquoted
                .parse_quoted_field_runtime(escaped_text, 0, quoted_config(unquoted_dialect, false),)
                .unwrap()
        );
        assert_eq!(fields(&unquoted, escaped_text), [b"an".to_vec()]);

        let mut unquoted_limit = engine_for(escaped_text, ParserSettings::unheaded(unquoted_dialect, Limits::new(100, 1, 100)));
        let error = unquoted_limit
            .parse_quoted_field_runtime(escaped_text, 0, quoted_config(unquoted_dialect, false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 1 });
        assert_eq!(error.location().byte, 2);

        let mut span_limit = engine_for(escaped, ParserSettings::unheaded(backslash_dialect, Limits::new(100, 100, 0)));
        let error = span_limit
            .parse_quoted_field_runtime(escaped, 0, quoted_config(backslash_dialect, false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 0);

        let eof = b"xx\"a\"";
        let mut eof_limit = engine_for(eof, ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 100)));
        eof_limit.location = start;
        let error = eof_limit
            .parse_quoted_field_runtime(eof, start, quoted_config(Dialect::default(), false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 2 });
        assert_eq!(error.location().byte, eof.len());

        let terminated = b"xx\"a\"\n";
        let mut terminated_limit = engine_for(terminated, ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 100)));
        terminated_limit.location = start;
        let error = terminated_limit
            .parse_quoted_field_runtime(terminated, start, quoted_config(Dialect::default(), false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 3 });
        assert_eq!(error.location().byte, terminated.len());

        let mut terminated_exact = engine_for(terminated, ParserSettings::unheaded(Dialect::default(), Limits::new(4, 100, 100)));
        terminated_exact.location = start;
        assert!(
            terminated_exact
                .parse_quoted_field_runtime(terminated, start, quoted_config(Dialect::default(), false),)
                .unwrap()
        );
        assert_eq!(terminated_exact.location, terminated.len());
    }

    #[test]
    fn round_four_dispatch_span_offsets_and_crlf_extent_are_exact() {
        let start = 2;
        let input = b"xxa\n";
        let mut settings = ParserSettings::unheaded(
            Dialect {
                escape: Escape::Mysql,
                ..Dialect::default()
            },
            Limits::new(1, 100, 100),
        );
        settings.format_tag = FormatTag::Custom;
        let mut dispatched = engine_for(input, settings);
        dispatched.location = start;
        let error = dispatched.parse_unquoted_field::<Dynamic>(input, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 1 });
        assert_eq!(error.location().byte, input.len());

        let runtime_input = b"xxabc,";
        let mut runtime = engine_for(
            runtime_input,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 0)),
        );
        runtime.location = start;
        let error = runtime
            .parse_unquoted_field_runtime(runtime_input, start, b',', b'"', b'\n', true, false, true)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 5);

        let crlf_input = b"xxabc\r\n";
        let crlf = Dialect {
            record_ending: RecordEnding::CrLf,
            ..Dialect::default()
        };
        let mut crlf_field = engine_for(crlf_input, ParserSettings::unheaded(crlf, Limits::new(100, 100, 0)));
        crlf_field.location = start;
        let error = crlf_field.general_unquoted_field::<true>(crlf_input, start, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 5);

        let terminated_input = b"xxabc\n";
        let mut terminated = engine_for(
            terminated_input,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 0)),
        );
        terminated.location = start;
        let error = terminated
            .general_unquoted_field::<false>(terminated_input, start, false)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 5);

        let delimiter_input = b"xxabc,";
        let mut delimiter = engine_for(
            delimiter_input,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 0)),
        );
        delimiter.location = start;
        let error = delimiter
            .general_unquoted_field::<false>(delimiter_input, start, false)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });
        assert_eq!(error.location().byte, 5);

        let quoted_crlf = b"xx\"a\"\r\n";
        let mut too_long = engine_for(quoted_crlf, ParserSettings::unheaded(Dialect::default(), Limits::new(4, 100, 100)));
        too_long.location = start;
        let error = too_long
            .parse_quoted_field_runtime(quoted_crlf, start, quoted_config(Dialect::default(), false))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 4 });
        assert_eq!(error.location().byte, quoted_crlf.len());

        let mut exact = engine_for(quoted_crlf, ParserSettings::unheaded(Dialect::default(), Limits::new(5, 100, 100)));
        exact.location = start;
        assert!(
            exact
                .parse_quoted_field_runtime(quoted_crlf, start, quoted_config(Dialect::default(), false),)
                .unwrap()
        );
        assert_eq!(exact.location, quoted_crlf.len());
    }

    #[test]
    fn round_four_quoted_record_limit_stops_before_the_next_field() {
        let input = b"\"a\",\"b\"\n";
        let mut engine = engine_for(input, ParserSettings::unheaded(Dialect::default(), Limits::new(3, 8, 8)));
        let error = engine.parse_record::<Dynamic>(input, 0, false).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 3 });
        assert_eq!(error.location().byte, 4);
        assert_eq!(error.location().field, 1);
    }

    #[test]
    fn a_quoted_field_ending_well_past_the_record_limit_does_not_panic() {
        for (input, limit, byte, field) in [
            (&b"\"abc\",x\n"[..], 4, 6, 1),
            (b"\"ab\"\"c\",x\n", 6, 8, 1),
            (b"a,\"abc\",x\n", 6, 8, 2),
        ] {
            let mut engine = engine_for(input, ParserSettings::unheaded(Dialect::default(), Limits::new(limit, 8, 8)));
            let error = engine.parse_record::<Dynamic>(input, 0, false).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit });
            assert_eq!((error.location().byte, error.location().field), (byte, field));
        }
    }
}
