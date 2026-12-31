// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The owned parse path, which copies fields into engine storage.

#[cfg(test)]
use core::cell::Cell;
use core::cmp;
use core::ops::{ControlFlow, Range};

#[cfg(any(
    all(test, target_arch = "x86_64"),
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use coseva_unsafe::record;
use coseva_unsafe::storage::RecordStorage;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use super::record_parser::try_parse_interior_record_structural_ascii;
#[cfg(target_arch = "x86_64")]
use super::record_parser::{
    try_parse_default_owned_quoted_with_token, try_parse_default_plain_packed_ascii_cached, try_parse_default_plain_packed_cached,
};
use super::scanner::StructuralScanner;
use super::{Engine, append_owned_segment, raw_field_is_null};
#[cfg(any(test, all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")))]
use crate::config::Dialect;
use crate::config::{Escape, Nulls, RecordEnding};
#[cfg(any(test, target_arch = "x86_64"))]
use crate::config::{FieldCount, Limits};
use crate::error::{Error, ErrorKind};
use crate::format::{CsvFormat, Dynamic};
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use crate::search::find1;
use crate::search::{find1_near, find2_near, find3_near};
#[cfg(any(test, all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")))]
use crate::span::Span;
#[cfg(test)]
std::thread_local! {
    static OWNED_SCALAR_FIELD_SEARCHES: Cell<usize> = const {
        Cell::new(0)
    };
    static OWNED_SCALAR_QUOTE_SEARCHES: Cell<usize> = const {
        Cell::new(0)
    };
}

#[cfg(test)]
mod remediation_tests;
#[cfg(test)]
mod survivor_tests;

/// How many records may follow a bailed one before the prediction re-tests.
///
/// The wrong prediction costs about twice what the right one saves, so this
/// trades a sixteenth of the win for a file that stops quoting after a while
/// correcting itself within sixteen records rather than never.
pub(super) const INTERIOR_QUOTE_RUN: u8 = 16;
#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
const WINDOW_OWNED_QUOTED_PROBE: usize = 128;

#[cold]
#[inline(never)]
fn unreachable_owned_unquoted_escape() -> ! {
    unreachable!("unquoted-escape dialects bypass the owned-bytes fast path")
}

impl Engine {
    #[cfg(target_arch = "x86_64")]
    pub(super) fn can_read_general_plain(&self) -> bool {
        !self.failed && self.plain_kernel && self.batched_plain && self.dialect.comment.is_none() && self.borrowed_quotes == 0
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds the static format and ASCII certification flags into the general plain fast path"
    )]
    pub(super) fn try_read_general_plain<F: CsvFormat, const CERTIFY_ASCII: bool>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        header: bool,
    ) -> bool {
        let start = self.location;
        if start == input.len() {
            return false;
        }
        output.clear_fields();
        if self
            .try_parse_owned_plain_kernel::<F, CERTIFY_ASCII>(input, output, start)
            .is_none()
        {
            if input.len() - start >= 64 {
                self.borrowed_quotes = INTERIOR_QUOTE_RUN;
            }
            return false;
        }
        let end = self.location;
        if self.dialect.record_ending == RecordEnding::CrLf
            && !self.plain_mask_cache.certified_strict_crlf_end(start, end)
            && !(end >= start + 2 && input[end - 2] == b'\r' && find1(b'\r', &input[start..end - 2]).is_none())
        {
            self.location = start;
            output.clear_fields();
            return false;
        }
        let expected = match self.field_count {
            FieldCount::Flexible => None,
            FieldCount::Exact(expected) => Some(expected),
            FieldCount::MatchFirst => self.expected_fields,
        };
        if expected.is_some_and(|expected| expected != output.len()) {
            self.location = start;
            output.clear_fields();
            return false;
        }
        if matches!(self.field_count, FieldCount::MatchFirst) && self.expected_fields.is_none() {
            self.expected_fields = Some(output.len());
        }
        let skip_nulls = match self.nulls {
            Nulls::Mysql => self.plain_mask_cache.certified_extra_byte_end(b'\\', start, end),
            Nulls::PostgresCsv => self.plain_mask_cache.certified_no_empty_fields_end(start, end),
            Nulls::None => true,
        };
        if !skip_nulls {
            self.mark_owned_nulls::<F>(output, header);
        }
        if self.trim.applies(header, false) {
            output.trim_fields_ascii();
        }
        output.set_null_aware(!header && self.nulls != Nulls::None);
        output.set_location(start..end, self.record_index);
        self.record_index += 1;
        if self.windowed {
            if end == input.len() {
                self.note_terminated();
            }
            self.fold_plain_record_terminator(start, true, b'\n');
        }
        true
    }

    fn owned_resume_window<'a>(&self, input: &'a [u8], record_start: usize, record_bytes: usize) -> Option<&'a [u8]> {
        let window_end = cmp::min(input.len(), record_start.saturating_add(record_bytes));
        input.get(self.location..window_end).filter(|window| !window.is_empty())
    }

    #[cfg(any(
        all(test, target_arch = "x86_64"),
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    fn try_parse_window_owned_quoted(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        max_span_offset: usize,
    ) -> bool {
        if !self.spans.begin(input, max_span_offset) {
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        }
        let Some((consumed, quoted, lines)) =
            record::try_parse_borrowed_quoted_counting::<b',', true>(input, record_start, &mut self.spans)
        else {
            // #[gamma::skip(return_value.default, reason = "bool::default() is false; preceding parser state updates still execute")]
            return false;
        };
        let fields = self.spans.resolved(input);
        output.reserve(fields.len(), consumed);
        for field in fields.fields() {
            output.append_field(field);
        }
        self.location = record_start + consumed;
        self.note_terminated();
        self.fold_record_lines(record_start, lines);
        if quoted {
            self.interior_quotes = INTERIOR_QUOTE_RUN;
        }
        true
    }

    #[cfg(target_arch = "x86_64")]
    fn try_parse_owned_quoted_kernel<F: CsvFormat, const CERTIFY_ASCII: bool>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        opens_quoted: bool,
    ) -> bool {
        let Some(token) = self.owned_quoted_clmul else {
            return false;
        };
        let parsed = if self.is_csv_format::<F>() {
            try_parse_default_owned_quoted_with_token::<b',', CERTIFY_ASCII>(token, input, record_start, output, self.windowed)
        } else {
            match self.plain_delimiter::<F>() {
                Some(b',') => {
                    try_parse_default_owned_quoted_with_token::<b',', CERTIFY_ASCII>(token, input, record_start, output, self.windowed)
                }
                Some(b'\t') => {
                    try_parse_default_owned_quoted_with_token::<b'\t', CERTIFY_ASCII>(token, input, record_start, output, self.windowed)
                }
                Some(b';') => {
                    try_parse_default_owned_quoted_with_token::<b';', CERTIFY_ASCII>(token, input, record_start, output, self.windowed)
                }
                Some(b'|') => {
                    try_parse_default_owned_quoted_with_token::<b'|', CERTIFY_ASCII>(token, input, record_start, output, self.windowed)
                }
                _ => None,
            }
        };
        let Some((consumed, quote_state, lines)) = parsed else {
            return false;
        };
        let quoted = quote_state.saw_quotes();
        self.location = record_start + consumed;
        self.note_terminated();
        if self.windowed {
            self.fold_record_lines(record_start, lines);
        } else if !quoted {
            self.fold_plain_record_terminator(record_start, true, b'\n');
        }
        if !opens_quoted && quoted {
            self.interior_quotes = INTERIOR_QUOTE_RUN;
        }
        true
    }

    /// Run the packed plain kernel built for this format's delimiter, if it
    /// has one.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "see `try_parse_owned_plain`")]
    fn try_parse_owned_plain_kernel<F: CsvFormat, const CERTIFY_ASCII: bool>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
    ) -> Option<bool> {
        if self.is_csv_format::<F>() {
            return self.try_parse_batched_owned_plain::<b',', CERTIFY_ASCII>(input, output, record_start);
        }
        match self.plain_delimiter::<F>()? {
            b',' => self.try_parse_batched_owned_plain::<b',', CERTIFY_ASCII>(input, output, record_start),
            b'\t' => self.try_parse_batched_owned_plain::<b'\t', CERTIFY_ASCII>(input, output, record_start),
            b';' => self.try_parse_batched_owned_plain::<b';', CERTIFY_ASCII>(input, output, record_start),
            b'|' => self.try_parse_batched_owned_plain::<b'|', CERTIFY_ASCII>(input, output, record_start),
            _ => None,
        }
    }

    /// Run the whole-record structural kernel built for this format's
    /// delimiter, if it has one.
    ///
    /// The kernel applies only the default limits and checks no field count,
    /// so it runs only for the configurations that have a whole-record parser.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn try_parse_interior_structural_ascii<F: CsvFormat>(
        &self,
        input: &[u8],
        output: &mut RecordStorage,
    ) -> Option<ControlFlow<usize, usize>> {
        self.owned_parser?;
        if self.is_csv_format::<F>() {
            return try_parse_interior_record_structural_ascii::<b','>(input, output);
        }
        match self.kernel_delimiter::<F>()? {
            b'\t' => try_parse_interior_record_structural_ascii::<b'\t'>(input, output),
            b';' => try_parse_interior_record_structural_ascii::<b';'>(input, output),
            b'|' => try_parse_interior_record_structural_ascii::<b'|'>(input, output),
            _ => None,
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates per-record call overhead on the hot plain-CSV owned path"
    )]
    fn try_parse_batched_owned_plain<const DELIMITER: u8, const CERTIFY_ASCII: bool>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
    ) -> Option<bool> {
        #[cfg(target_arch = "x86_64")]
        {
            if !self.batched_plain {
                return None;
            }
            let consumed = if CERTIFY_ASCII {
                try_parse_default_plain_packed_ascii_cached::<DELIMITER>(input, record_start, output, &mut self.plain_mask_cache)?
            } else {
                try_parse_default_plain_packed_cached::<DELIMITER>(input, record_start, output, &mut self.plain_mask_cache)?
            };
            if !self.batched_plain_unchecked {
                let end = record_start + consumed;
                let escaped = self.dialect.escape.unquoted_byte().is_some_and(|escape| {
                    !self.plain_mask_cache.certified_extra_byte_end(escape, record_start, end)
                        && find1(escape, &input[record_start..end]).is_some()
                });
                if escaped
                    || consumed > self.limits.max_record_bytes
                    || output.len() > self.limits.max_fields
                    || (consumed > self.limits.max_field_bytes && output.any_field_longer_than(self.limits.max_field_bytes))
                {
                    output.clear_fields();
                    return None;
                }
            }
            // gamma::skip(assign_value.default, reason = "resetting the packed-parser location to zero reports a completed record without consuming it, so callers repeatedly append the same record")
            self.location = record_start + consumed;
            Some(true)
        }
        #[cfg(not(target_arch = "x86_64"))]
        None
    }

    pub(super) fn parse_owned_record<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        header: bool,
    ) -> Result<(), Error> {
        self.parse_owned_record_mode::<F, false>(input, output, record_start, header)
    }

    pub(super) fn parse_owned_text_record<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        _: bool,
    ) -> Result<(), Error> {
        self.parse_owned_record_mode::<F, true>(input, output, record_start, false)
    }

    fn parse_owned_record_mode<F: CsvFormat, const CERTIFY_ASCII: bool>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        header: bool,
    ) -> Result<(), Error> {
        let record_origin = record_start;
        if self.fmt_plain_kernel::<F>() {
            match self.parse_owned_record_fast::<F, CERTIFY_ASCII>(input, output, record_origin, header) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(_) => return self.reparse_owned_failure::<F>(input, output, record_origin, header),
            }
            // If a fast path already appended prefix fields before bailing,
            // a failure in the resumed scalar suffix must still be settled from
            // `record_origin` because the fast prefix may have split on an
            // escaped delimiter. When the fast path left `output` empty at
            // `record_origin`, the scalar parse is already authoritative.
            let from_origin = self.location == record_origin && output.is_empty();
            return match self.parse_owned_record_scalar::<F>(input, output, record_origin, header) {
                Ok(()) => Ok(()),
                Err(error) if from_origin || (self.speculative_window && error.kind() == ErrorKind::UnterminatedQuotedField) => Err(error),
                Err(_) => self.reparse_owned_failure::<F>(input, output, record_origin, header),
            };
        }
        self.parse_owned_record_scalar::<F>(input, output, record_origin, header)
    }

    fn parse_owned_record_fast<F: CsvFormat, const CERTIFY_ASCII: bool>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        header: bool,
    ) -> Result<bool, Error> {
        let record_origin = record_start;
        {
            // The second test is the shape prediction. It is deliberately all
            // this adds to the unquoted path -- one load and one branch -- with
            // the bookkeeping inside the branch it guards. Hoisting the quote
            // comparison into a local ahead of the guard, so that only a
            // predicted record spends from the count, measured worse: it costs
            // the unquoted corpora 1.3% rather than 0.7%, for a 1% saving on
            // the leading-quoted ones. Leave the ordering to the compiler.
            let opens_quoted = input[record_start] == self.fmt_quote::<F>();
            if self.fmt_quoting_enabled::<F>() && (opens_quoted || self.interior_quotes != 0) {
                self.interior_quotes = self.interior_quotes.saturating_sub(1);
                #[cfg(target_arch = "x86_64")]
                if self.owned_parser.is_some()
                    && self.batched_plain_unchecked
                    && self.dialect.escape == Escape::DoubleQuote
                    && self.limits == Limits::DEFAULT
                    && self.field_count == FieldCount::Flexible
                    && self.nulls == Nulls::None
                    && self.try_parse_owned_quoted_kernel::<F, CERTIFY_ASCII>(input, output, record_start, opens_quoted)
                {
                    return Ok(true);
                }
                #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                if self.windowed
                    && self.dialect == Dialect::CSV
                    && self.owned_parser.is_some()
                    && input[record_start..]
                        .get(..WINDOW_OWNED_QUOTED_PROBE)
                        .is_some_and(|prefix| find1(b'\n', prefix).is_none())
                    && self.try_parse_window_owned_quoted(input, output, record_start, Span::MAX_OFFSET)
                {
                    return Ok(true);
                }
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if CERTIFY_ASCII && !opens_quoted {
                    if self.ascii_structural_backoff != 0 {
                        self.ascii_structural_backoff -= 1;
                    } else {
                        match self.try_parse_interior_structural_ascii::<F>(&input[record_start..], output) {
                            Some(ControlFlow::Break(consumed)) => {
                                self.ascii_structural_succeeded = true;
                                self.location = record_start + consumed;
                                return Ok(true);
                            }
                            _ => {
                                // Back off one record after a prior hit so occasional fallbacks
                                // re-probe quickly, or three records before any hit so
                                // consistently incompatible rows avoid probing every record.
                                self.ascii_structural_backoff = if self.ascii_structural_succeeded { 1 } else { 3 };
                            }
                        }
                    }
                }
                // Selected quote-aware parsers consume whole records. The
                // prediction also admits records whose first field is plain.
                if opens_quoted {
                    if let Some(parse) = self.quoted_prefix_parser {
                        match parse(&input[record_start..], output) {
                            Some(ControlFlow::Break(consumed)) if output.len() <= self.limits.max_fields => {
                                // gamma::skip(assign_value.default, reason = "resetting the quoted-prefix location to zero reports success without consuming the record and causes unbounded caller retries")
                                self.location = record_start + consumed;
                                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "a selected quoted-prefix parser requires Flexible field count, so this validation cannot fail")]
                                self.validate_field_count(input, output.len())?;
                                return Ok(true);
                            }
                            Some(_) | None => output.clear_fields(),
                        }
                    } else if let Some(parse) = self.owned_parser {
                        if let Some(consumed) = parse(&input[record_start..], output) {
                            self.location = record_start + consumed;
                            return Ok(true);
                        }
                        output.clear_fields();
                    }
                } else if
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the helper can fail only through validate_field_count; every selected interior-prefix parser requires Flexible field count, and its other paths return Ok")]
                self.parse_owned_interior_prefix(input, output, record_origin)? {
                    return Ok(true);
                }
            } else {
                let parse = const {
                    if CERTIFY_ASCII {
                        Self::try_parse_owned_plain_ascii::<F>
                    } else {
                        Self::try_parse_owned_plain::<F>
                    }
                };
                if parse(self, input, output, record_start)? {
                    #[cfg(target_arch = "x86_64")]
                    if !matches!(self.nulls, Nulls::Mysql)
                        || !self.plain_mask_cache.certified_no_byte(input, record_start, self.location, b'\\')
                    {
                        self.mark_owned_nulls::<F>(output, header);
                    }
                    #[cfg(not(target_arch = "x86_64"))]
                    self.mark_owned_nulls::<F>(output, header);
                    self.validate_field_count(input, output.len())?;
                    return Ok(true);
                }
                // This record held a quote the scan had to bail at, so predict
                // the next few have one too and switch predicted interior-quote
                // rows to the whole-record handoff parser rather than re-entering
                // the plain kernel and bailing at the same column. No reset is
                // needed when the scan runs to the end: the count only decays,
                // and a record that reaches here is the only thing that renews it.
                self.interior_quotes = INTERIOR_QUOTE_RUN;
                self.interior_prefix_parser = self.interior_handoff_parser;
                // Unlike the borrowed kernel, this one keeps the unquoted
                // fields it parsed before it hit the quote that made it bail,
                // so that prefix needs the same NULL pass. Anything the resume
                // or scalar fallback appends afterwards handles its own fields.
                self.mark_owned_nulls::<F>(output, header);
                // Try the whole-suffix quote-aware parser from the bail point
                // before falling back to field-by-field scalar parsing.
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the helper can fail only through validate_field_count; every selected quoted-prefix parser requires Flexible field count, and its other paths return Ok")]
                if self.resume_owned_after_interior_quote(input, output, record_origin)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Settle a record the owned parser failed on.
    ///
    /// The kernels check limits where they find separators, and the plain
    /// kernel splits on escaped delimiters. They can therefore name a
    /// different limit or byte than the scalar parser, or reject a record the
    /// scalar parser accepts. The scalar parser is the reference, so a record
    /// a kernel failed on is parsed again with it, and its result stands.
    #[cold]
    #[inline(never)]
    pub(super) fn reparse_owned_failure<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        header: bool,
    ) -> Result<(), Error> {
        output.clear_fields();
        self.location = record_start;
        self.parse_owned_record_scalar::<F>(input, output, record_start, header)
    }

    /// Parse the rest of a record field by field, from `self.location`.
    fn parse_owned_record_scalar<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        header: bool,
    ) -> Result<(), Error> {
        loop {
            self.skip_delimiter_spaces_for::<F>(input, record_start, output.len())?;
            let outcome = if input.get(self.location) == Some(&self.fmt_quote::<F>()) && self.fmt_quoting_enabled::<F>() {
                self.parse_owned_quoted_field(input, output, record_start)?
            } else {
                self.parse_owned_unquoted_field(input, output, record_start, header)?
            };
            if matches!(outcome, ControlFlow::Break(())) {
                self.validate_field_count(input, output.len())?;
                return Ok(());
            }
        }
    }

    /// Parse a predicted record whose first byte is not a quote.
    ///
    /// An observed interior quote selects the whole-record structural parser
    /// for later predicted records. That parser tries the vector kernel when
    /// available and falls back to the whole-record scalar parser.
    /// Construction and reset leave this prediction inactive.
    ///
    /// Kept out-of-line (`#[inline(never)]`) so the hot plain-CSV path in
    /// `parse_owned_record_mode` stays compact without spilling registers for
    /// this cold prediction branch.
    ///
    /// Returns `Ok(true)` when the record is fully parsed. `Ok(false)` leaves
    /// `output` and `self.location` as the general loop needs them -- either to
    /// finish a record no scalar parser is configured for, or to reproduce a
    /// malformed record's exact error from where it began.
    ///
    /// Kept out of line so the common unquoted owned-parser loop stays compact
    /// and avoids register-pressure spills from interior-quote recovery.
    #[inline(never)]
    fn parse_owned_interior_prefix(&mut self, input: &[u8], output: &mut RecordStorage, record_start: usize) -> Result<bool, Error> {
        let Some(parse) = self.interior_prefix_parser else {
            // A dialect with a whole-record scalar parser but no interior one
            // reads the predicted record whole, the scan the prediction routed
            // it here to take.
            if let Some(parse) = self.owned_parser {
                if let Some(consumed) = parse(&input[record_start..], output) {
                    self.location = record_start + consumed;
                    return Ok(true);
                }
                output.clear_fields();
            }
            return Ok(false);
        };
        // The interior parser caps its own scan at the record-length limit
        // measured from the slice start, which is `record_start`, so a deep
        // interior quote cannot buy the record extra length and no outer window
        // is needed here.
        match parse(&input[record_start..], output) {
            // The predicted record turned out plain and was read to its end; the
            // misprediction cost one scalar pass and nothing more. The eligible
            // config marks no nulls and counts flexibly, so neither pass runs.
            Some(ControlFlow::Break(consumed))
                if
                // #[gamma::skip(match_guard.always_true, tag = "equivalent", reason = "a selected interior-prefix parser already enforces DEFAULT.max_fields, and its selection requires DEFAULT limits")]
                output.len() <= self.limits.max_fields =>
            {
                self.location = record_start + consumed;
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "a selected interior-prefix parser requires Flexible field count, so this validation cannot fail")]
                self.validate_field_count(input, output.len())?;
                Ok(true)
            }
            // The record was malformed or exceeded `max_fields`; the general
            // loop reproduces its error from `record_start`, where
            // `self.location` still points.
            Some(_) | None => {
                output.clear_fields();
                Ok(false)
            }
        }
    }

    /// Finish the quoted suffix where the plain kernel stopped.
    ///
    /// Selected quote-aware parsers consume the complete suffix or decline.
    /// Kept out-of-line (`#[inline(never)]`) so the plain-CSV hot loop in
    /// `parse_owned_record_mode` does not absorb this cold fallback frame.
    ///
    /// Returns `Ok(true)` when the record is finished. `Ok(false)` leaves
    /// `output` and `self.location` at the bail point so the general scalar
    /// loop can finish a declined suffix (for example under custom limits or
    /// unsupported dialects) or reproduce a malformed record's exact error.
    ///
    /// Kept out of line so the unquoted plain-scan hot loop stays compact
    /// and free of interior-quote recovery spills.
    #[inline(never)]
    fn resume_owned_after_interior_quote(&mut self, input: &[u8], output: &mut RecordStorage, record_start: usize) -> Result<bool, Error> {
        self.resume_owned_after_interior_quote_with_budget(input, output, record_start, self.limits.max_record_bytes)
    }

    fn resume_owned_after_interior_quote_with_budget(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        record_bytes: usize,
    ) -> Result<bool, Error> {
        let Some(parse) = self.quoted_prefix_parser else {
            return Ok(false);
        };
        let Some(window) = self.owned_resume_window(input, record_start, record_bytes) else {
            return Ok(false);
        };
        let quote_start = self.location;
        let settled_fields = output.len();
        let settled_bytes = output.bytes_len();
        if let Some(ControlFlow::Break(consumed)) = parse(window, output) {
            // gamma::skip(assign_value.default, reason = "resetting the resumed quoted-field location to zero reports completion without consuming the record and causes repeated output growth")
            self.location = quote_start + consumed;
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "a selected quoted parser requires Flexible field count, so this validation cannot fail")]
            self.validate_field_count(input, output.len())?;
            Ok(true)
        } else {
            output.truncate_storage(settled_fields, settled_bytes);
            Ok(false)
        }
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the hot call site passes `resume == record_start`, and only inlining lets that fold back into the single-variable loop the kernel had before the resume parameter existed"
    )]
    fn try_parse_owned_plain<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
    ) -> Result<bool, Error> {
        #[cfg(target_arch = "x86_64")]
        if let Some(res) = self.try_parse_owned_plain_kernel::<F, false>(input, output, record_start) {
            return Ok(res);
        }
        self.try_parse_owned_plain_from::<F>(input, output, record_start, record_start)
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "see `try_parse_owned_plain`")]
    fn try_parse_owned_plain_ascii<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
    ) -> Result<bool, Error> {
        #[cfg(target_arch = "x86_64")]
        if let Some(res) = self.try_parse_owned_plain_kernel::<F, true>(input, output, record_start) {
            return Ok(res);
        }
        self.try_parse_owned_plain_from::<F>(input, output, record_start, record_start)
    }

    // gamma::skip(fn_value.ok, reason = "returning Ok(false) from the structural record kernel suppresses every successful record boundary and drives unbounded fallback retries")
    /// Run the plain kernel from `resume`, which need not be where the record
    /// began.
    ///
    /// `record_start` is still what the record-length limit is measured from,
    /// so a record whose quoted head is already parsed cannot buy itself extra
    /// length by handing the rest over.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "see `try_parse_owned_plain`")]
    fn try_parse_owned_plain_from<F: CsvFormat>(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        resume: usize,
    ) -> Result<bool, Error> {
        let scan_end = cmp::min(
            input.len(),
            record_start.saturating_add(self.limits.max_record_bytes.saturating_add(1)),
        );
        let mut structural = StructuralScanner::resume(
            &input[..scan_end],
            self.fmt_delimiter::<F>(),
            self.fmt_quote::<F>(),
            self.fmt_terminator::<F>(),
            resume,
        );
        let mut field_start = resume;
        for mut block in &mut structural {
            while let Some((cursor, byte)) = block.next_match() {
                if byte == self.fmt_delimiter::<F>() {
                    if cursor > field_start {
                        self.push_owned_field(input, output, field_start..cursor, cursor)?;
                        field_start = cursor + 1;
                    } else if cursor == field_start {
                        let mut after_run = cursor;
                        while after_run < scan_end && input[after_run] == self.fmt_delimiter::<F>() {
                            // gamma::skip(stmt.delete_assign, reason = "not advancing through an empty-field delimiter run leaves the inner loop on the same delimiter forever")
                            // gamma::skip(literal.int_decrement, reason = "a zero delimiter-run increment leaves the scanner on the same delimiter forever")
                            after_run += 1;
                        }
                        let count = after_run - cursor;
                        let available = self.limits.max_fields - output.len();
                        if count > available {
                            return Err(self.error_for(
                                input,
                                ErrorKind::TooManyFields {
                                    limit: self.limits.max_fields,
                                },
                                cursor + available,
                                self.limits.max_fields,
                            ));
                        }
                        output.append_empty_fields(count);
                        field_start = after_run;
                    }
                } else if byte == self.fmt_quote::<F>()
                    && self.fmt_quoting_enabled::<F>()
                    && (cursor == field_start || !self.fmt_permits_unquoted_quotes::<F>())
                {
                    if cursor != field_start {
                        // gamma::skip(result.err_to_ok, reason = "turning an unexpected interior quote into success leaves the parser cursor on that quote and causes repeated fallback attempts")
                        return Err(self.error_for(input, ErrorKind::UnexpectedQuote, cursor, output.len()));
                    }
                    self.location = cursor;
                    return Ok(false);
                } else if self.is_terminator(byte) {
                    let field_end =
                        if self.fmt_record_ending::<F>() == RecordEnding::Newline && cursor > field_start && input[cursor - 1] == b'\r' {
                            cursor - 1
                        } else {
                            cursor
                        };
                    self.push_owned_field(input, output, field_start..field_end, cursor)?;
                    self.location = cursor + 1;
                    self.check_record_limit_for(input, record_start, self.location, output.len())?;
                    return Ok(true);
                }
            }
        }
        if scan_end < input.len() {
            return Err(self.error_for(
                input,
                ErrorKind::RecordTooLarge {
                    limit: self.limits.max_record_bytes,
                },
                scan_end,
                output.len(),
            ));
        }
        self.push_owned_field(input, output, field_start..scan_end, scan_end)?;
        self.location = scan_end;
        self.check_record_limit_for(input, record_start, self.location, output.len())?;
        Ok(true)
    }

    /// Mark the NULL fields of a record the owned plain kernel produced.
    ///
    /// Resolved here rather than once per record higher up: doing it up front
    /// measured +`2.9%` on the runtime-configured dialect benchmark, where the
    /// dialect is a real load instead of a constant, which is more than the
    /// NULL support costs in total.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "for a static Nulls::None format the guard folds to nothing, which is the whole point of taking the format as a parameter"
    )]
    fn mark_owned_nulls<F: CsvFormat>(&self, output: &mut RecordStorage, header: bool) {
        if header {
            return;
        }
        let nulls = self.fmt_nulls::<F>();
        match nulls {
            Nulls::None => {}
            Nulls::PostgresCsv => output.mark_empty_null_fields(),
            Nulls::Mysql => output.mark_null_fields(|field| field == b"\\N"),
        }
    }

    /// Push one unquoted owned field from the scalar fallback, as a NULL when
    /// the dialect says so.
    ///
    /// The plain kernel gets this from [`crate::byte_record::ByteRecord::mark_null_fields`]
    /// instead, but the fallback also parses records containing quoted fields,
    /// which are never NULL and which a pass over the finished record could no
    /// longer tell apart.
    fn push_owned_unquoted(
        &self,
        input: &[u8],
        output: &mut RecordStorage,
        range: Range<usize>,
        at: usize,
        nulls: Nulls,
    ) -> Result<(), Error> {
        if raw_field_is_null(nulls, &input[range.clone()]) {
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
            output.append_null_field();
            return Ok(());
        }
        self.push_owned_field(input, output, range, at)
    }

    // gamma::skip(fn_value.ok, reason = "forcing every unquoted field parse to report a non-terminal field leaves EOF and terminator records in an unbounded outer field loop")
    fn parse_owned_unquoted_field(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
        header: bool,
    ) -> Result<ControlFlow<()>, Error> {
        let nulls = if header { Nulls::None } else { self.nulls };
        let field_start = self.location;
        let scan_end = self.scan_end(input, record_start, field_start);
        let remaining = &input[self.location..scan_end];
        #[cfg(test)]
        OWNED_SCALAR_FIELD_SEARCHES.with(|count| count.set(count.get() + 1));
        let special = if self.syntax.quoting_enabled() && !self.syntax.permits_unquoted_quotes() {
            find3_near(
                self.dialect.delimiter,
                self.dialect.quote,
                self.dialect.record_ending.byte(),
                remaining,
            )
        } else {
            find2_near(self.dialect.delimiter, self.dialect.record_ending.byte(), remaining)
        }
        .map(|relative| self.location + relative);

        let at = match special {
            Some(at) => at,
            None if self.dialect.record_ending == RecordEnding::Newline && self.window_splits_crlf(input, field_start, scan_end) => {
                scan_end
            }
            None => {
                let range = field_start..scan_end;
                self.check_scan_end_for(input, scan_end, record_start, range.start, output.len())?;
                self.push_owned_unquoted(input, output, range, scan_end, nulls)?;
                self.location = scan_end;
                return Ok(ControlFlow::Break(()));
            }
        };

        let byte = input[at];
        if byte == self.dialect.quote {
            // gamma::skip(result.err_to_ok, reason = "accepting an unexpected quote without moving the cursor makes the outer owned parser retry the same field forever")
            return Err(self.error_for(input, ErrorKind::UnexpectedQuote, at, output.len()));
        }
        let field_end = if self.is_terminator(byte)
            && self.dialect.record_ending == RecordEnding::Newline
            && at > field_start
            && input[at - 1] == b'\r'
        {
            at - 1
        } else {
            at
        };
        self.push_owned_unquoted(input, output, field_start..field_end, at, nulls)?;
        self.location = at + 1;
        self.check_record_limit_for(input, record_start, self.location, output.len())?;
        Ok(if self.is_terminator(byte) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        })
    }

    // gamma::skip(fn_value.ok, reason = "forcing every quoted field to report a non-terminal field leaves completed records in an unbounded outer field loop")
    fn parse_owned_quoted_field(
        &mut self,
        input: &[u8],
        output: &mut RecordStorage,
        record_start: usize,
    ) -> Result<ControlFlow<()>, Error> {
        if output.len() == self.limits.max_fields {
            return Err(self.error_for(
                input,
                ErrorKind::TooManyFields {
                    limit: self.limits.max_fields,
                },
                self.location,
                output.len(),
            ));
        }

        let content_start = self.location + 1;
        let mut segment_start = content_start;
        let mut cursor = content_start;
        let decoded_start = output.bytes_len();
        loop {
            let scan_end = self.scan_end(input, record_start, content_start);
            if !matches!(cursor.cmp(&scan_end), cmp::Ordering::Less) {
                self.check_scan_end_for(input, scan_end, record_start, content_start, output.len())?;
                // gamma::skip(result.err_to_ok, reason = "accepting a quote that reaches the scan boundary without moving location makes the outer parser retry the same unterminated field")
                return Err(self.error_for(input, ErrorKind::UnterminatedQuotedField, scan_end, output.len()));
            }
            #[cfg(test)]
            OWNED_SCALAR_QUOTE_SEARCHES.set(OWNED_SCALAR_QUOTE_SEARCHES.get() + 1);
            let found = match self.dialect.escape {
                Escape::DoubleQuote => find1_near(self.dialect.quote, &input[cursor..scan_end]),
                Escape::Backslash(escape) => find2_near(self.dialect.quote, escape, &input[cursor..scan_end]),
                Escape::Mysql | Escape::Unquoted(_) => unreachable_owned_unquoted_escape(),
            }
            .map(|relative| cursor + relative);

            let Some(at) = found else {
                self.check_scan_end_for(input, scan_end, record_start, content_start, output.len())?;
                // gamma::skip(result.err_to_ok, reason = "accepting a missing closing quote without moving location leaves the parser retrying the same unterminated field")
                return Err(self.error_for(input, ErrorKind::UnterminatedQuotedField, scan_end, output.len()));
            };
            match self.dialect.escape {
                Escape::DoubleQuote if input.get(at + 1) == Some(&self.dialect.quote) => {
                    // Search bounds prove `segment_start <= at <= input.len()`.
                    let segment = &input[segment_start..at];
                    append_owned_segment(output, segment);
                    output.push_byte(self.dialect.quote);
                    self.check_scratch_limit_for(input, decoded_start, output.bytes_len(), at, output.len())?;
                    // gamma::skip(stmt.delete_assign, reason = "not advancing past a doubled quote makes the quote search rediscover the same escape and append bytes without bound")
                    // gamma::skip(arith.add_to_sub, reason = "moving backward after a doubled quote repeatedly reparses the same quoted segment and exhausts memory")
                    // gamma::skip(literal.int_to_zero, reason = "a zero doubled-quote width leaves the cursor on the same quote pair forever")
                    cursor = at + 2;
                    segment_start = cursor;
                }
                Escape::Backslash(escape) if input[at] == escape => {
                    let Some(&escaped) = input.get(at + 1) else {
                        // gamma::skip(result.err_to_ok, reason = "accepting a trailing escape without moving the cursor makes the quoted-field loop retry it forever")
                        return Err(self.error_for(input, ErrorKind::InvalidEscape(escape), at, output.len()));
                    };
                    if escaped != self.dialect.quote && escaped != escape && !self.syntax.permits_any_backslash_escape() {
                        // gamma::skip(result.err_to_ok, reason = "accepting an invalid escape without moving the cursor leaves the parser repeatedly examining the same escape")
                        return Err(self.error_for(input, ErrorKind::InvalidEscape(escaped), at + 1, output.len()));
                    }
                    // Search bounds prove `segment_start <= at <= input.len()`.
                    let segment = &input[segment_start..at];
                    append_owned_segment(output, segment);
                    output.push_byte(escaped);
                    self.check_scratch_limit_for(input, decoded_start, output.bytes_len(), at, output.len())?;
                    // gamma::skip(stmt.delete_assign, reason = "not advancing past a backslash escape makes the quote search rediscover it and append decoded bytes without bound")
                    // gamma::skip(arith.add_to_sub, reason = "moving backward after a backslash escape repeatedly reparses the same segment and exhausts memory")
                    // gamma::skip(literal.int_to_zero, reason = "a zero escape width leaves the quoted-field cursor on the same escape forever")
                    cursor = at + 2;
                    segment_start = cursor;
                }
                _ => {
                    // Search bounds prove `segment_start <= at <= input.len()`.
                    let segment = &input[segment_start..at];
                    append_owned_segment(output, segment);
                    output.finish_field();
                    return self.finish_owned_quoted_field(input, output.len(), record_start, at + 1);
                }
            }
        }
    }

    fn finish_owned_quoted_field(
        &mut self,
        input: &[u8],
        field_count: usize,
        record_start: usize,
        after_quote: usize,
    ) -> Result<ControlFlow<()>, Error> {
        let after_quote = self.skip_compatible_post_quote_whitespace::<Dynamic>(input, after_quote);
        let Some(&next) = input.get(after_quote) else {
            self.location = after_quote;
            self.check_record_limit_for(input, record_start, self.location, field_count)?;
            return Ok(ControlFlow::Break(()));
        };
        if next == self.dialect.delimiter {
            self.location = after_quote + 1;
            // The next field's scan window ends at the record limit, so a
            // start past that limit must be rejected here.
            self.check_record_limit_for(input, record_start, self.location, field_count)?;
            return Ok(ControlFlow::Continue(()));
        }
        if self.is_terminator(next) {
            self.location = after_quote + 1;
            self.check_record_limit_for(input, record_start, self.location, field_count)?;
            return Ok(ControlFlow::Break(()));
        }
        if self.dialect.record_ending == RecordEnding::Newline && next == b'\r' && input.get(after_quote + 1) == Some(&b'\n') {
            self.location = after_quote + 2;
            self.check_record_limit_for(input, record_start, self.location, field_count)?;
            return Ok(ControlFlow::Break(()));
        }
        Err(self.error_for(
            input,
            ErrorKind::UnexpectedByteAfterQuote(next),
            after_quote,
            field_count.saturating_sub(1),
        ))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_arch = "x86_64")]
    use core::hint;
    use std::panic;

    #[cfg(target_arch = "x86_64")]
    use coseva_unsafe::search::{avx2_available, popcnt_available};

    use super::*;
    #[cfg(target_arch = "x86_64")]
    use crate::config::{BlankRecords, Whitespace};
    use crate::config::{FormatTag, ParserSettings, Recovery, Syntax};
    #[cfg(target_arch = "x86_64")]
    use crate::engine::record_parser::{default_plain_packed_available, try_parse_default_record};
    use crate::format::Csv;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn unsupported_cached_delimiters_preserve_owned_output_for_scalar_fallback() {
        let input = b"a:b\n";
        let dialect = Dialect::new(b':', b'"', RecordEnding::Newline, Escape::DoubleQuote).expect("custom delimiter");
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        engine.plain_delimiter = Some(b':');
        engine.kernel_delimiter = Some(b':');
        engine.owned_parser = Some(try_parse_default_record::<false>);
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        let parse: fn(&mut Engine, &[u8], &mut RecordStorage, usize) -> Option<bool> =
            hint::black_box(Engine::try_parse_owned_plain_kernel::<Dynamic, false>);
        assert_eq!(parse(&mut engine, input, &mut output, 0), None);
        assert_eq!(engine.try_parse_interior_structural_ascii::<Dynamic>(input, &mut output), None);
        assert!(!engine.try_parse_owned_quoted_kernel::<Dynamic, false>(input, &mut output, 0, false));
        assert_eq!(fields(&output), [b"retained"]);
        assert_eq!(engine.location, 0);
        if record::default_plain_packed_available() {
            for delimiter in *b",\t;|" {
                let input = [b'a', delimiter, b'b', b'\n'];
                let dialect = Dialect { delimiter, ..Dialect::CSV };
                let mut engine = Engine::from_config(&input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
                engine.batched_plain = true;
                engine.owned_parser = Some(try_parse_default_record::<false>);
                let mut output = RecordStorage::new();
                assert_eq!(
                    engine.try_parse_owned_plain_kernel::<Dynamic, false>(&input, &mut output, 0),
                    Some(true),
                );
                assert_eq!(fields(&output), [b"a", b"b"]);
                assert_eq!(engine.try_parse_interior_structural_ascii::<Dynamic>(&input, &mut output), None);
                assert_eq!(fields(&output), [b"a", b"b"]);
                let input = [b'"', b'a', b'"', delimiter, b'b', b'\n'];
                let mut settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
                settings.nulls = Nulls::PostgresCsv;
                let mut engine = Engine::from_config(&input, settings);
                if engine.owned_quoted_clmul.is_some() {
                    let mut output = RecordStorage::new();
                    assert!(engine.try_parse_owned_quoted_kernel::<Dynamic, false>(&input, &mut output, 0, true));
                    assert_eq!(fields(&output), [b"a", b"b"]);
                    assert_eq!(engine.location, input.len());
                }
            }
        }
    }

    #[test]
    fn a_backslash_pair_crossing_the_field_limit_reports_the_decoded_overflow() {
        let input = b"\"a\\\"\"\n";
        let dialect = Dialect::new(b',', b'"', RecordEnding::Newline, Escape::Backslash(b'\\')).expect("backslash dialect");
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::new(100, 1, 10)));
        let mut output = RecordStorage::new();
        let error = engine
            .parse_owned_quoted_field(input, &mut output, 0)
            .expect_err("the escaped quote exceeds the field limit");
        assert_owned_error(&error, ErrorKind::FieldTooLarge { limit: 1 }, 2, 0);
        let doubled = b"\"a\"\"\"\n";
        let mut engine = Engine::from_config(doubled, ParserSettings::unheaded(Dialect::CSV, Limits::new(100, 1, 10)));
        let error = engine.parse_owned_quoted_field(doubled, &mut RecordStorage::new(), 0).unwrap_err();
        assert_owned_error(&error, ErrorKind::FieldTooLarge { limit: 1 }, 2, 0);
        for (input, failure) in [(b"\"a\\\"b\"\n".as_slice(), false), (b"\"a\\", true)] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, Limits::DEFAULT));
            let mut output = RecordStorage::new();
            let result = engine.parse_owned_quoted_field(input, &mut output, 0);
            if failure {
                assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidEscape(b'\\'));
            } else {
                assert_eq!(result.unwrap(), ControlFlow::Break(()));
                assert_eq!(fields(&output), [b"a\"b"]);
                assert_eq!(engine.location, input.len());
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn general_plain_reads_skip_empty_prefixes_and_reject_mismatched_widths() {
        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.blank_records = BlankRecords::Skip;
        let mut empty = Engine::from_config(b"", settings);
        empty.batched_plain = true;
        assert!(!empty.try_read_general_plain::<Dynamic, false>(b"", &mut RecordStorage::new(), false));
        if !record::default_plain_packed_available() {
            return;
        }
        for field_count in [FieldCount::Exact(1), FieldCount::MatchFirst] {
            let input = b"a,b\n";
            let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
            settings.field_count = field_count;
            let mut engine = Engine::from_config(input, settings);
            engine.batched_plain = true;
            engine.expected_fields = Some(1);
            let mut output = RecordStorage::new();
            assert!(!engine.try_read_general_plain::<Dynamic, false>(input, &mut output, false));
            assert_eq!(output.len(), 0);
            assert_eq!(engine.location, 0);
        }
    }

    #[test]
    fn the_quoted_only_parser_rejects_unquoted_escape_modes() {
        let input = b"\"value\"\n";
        for escape in [Escape::Mysql, Escape::Unquoted(b'\\')] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect { escape, ..Dialect::CSV }, Limits::DEFAULT));
            let mut output = RecordStorage::new();
            let result = panic::catch_unwind(panic::AssertUnwindSafe(|| engine.parse_owned_quoted_field(input, &mut output, 0)));
            result.expect_err("the quoted-only parser rejects this internal dispatch");
            assert_eq!(output.len(), 0);
            assert_eq!(engine.location, 0);
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[test]
    fn quoted_window_rejects_unrepresentable_spans_before_changing_output() {
        let input = b"\"value\"\n";
        let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut output = RecordStorage::new();
        output.append_field(b"retained");
        assert!(!engine.try_parse_window_owned_quoted(input, &mut output, 0, input.len() - 1));
        assert_eq!(fields(&output), [b"retained"]);
        assert_eq!(engine.location, 0);
        #[cfg(target_arch = "x86_64")]
        let simd = avx2_available() && popcnt_available();
        #[cfg(target_arch = "aarch64")]
        let simd = true;
        if simd {
            assert!(engine.try_parse_window_owned_quoted(input, &mut output, 0, Span::MAX_OFFSET));
            assert_eq!(fields(&output), [b"retained".as_slice(), b"value"]);
            assert_eq!(engine.location, input.len());
            let input = b"plain\n";
            let mut engine = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
            engine.interior_quotes = 2;
            output.clear();
            assert!(engine.try_parse_window_owned_quoted(input, &mut output, 0, Span::MAX_OFFSET));
            assert_eq!(fields(&output), [b"plain"]);
            assert_eq!(engine.interior_quotes, 2);
            assert_eq!(engine.location, input.len());
        }
        assert!(!engine.try_parse_window_owned_quoted(b"\"unfinished", &mut output, 0, Span::MAX_OFFSET));
    }

    fn assert_owned_error(error: &Error, kind: ErrorKind, byte: usize, field: usize) {
        assert_eq!(error.kind(), kind);
        assert_eq!(error.location().byte, byte);
        assert_eq!(error.location().field, field);
    }

    fn fields(output: &RecordStorage) -> Vec<&[u8]> {
        output.iter().collect()
    }

    fn configure_prediction_parsers(engine: &mut Engine) {
        engine.interior_prefix_parser = engine.interior_handoff_parser;
        #[cfg(target_arch = "x86_64")]
        {
            engine.owned_quoted_clmul = None;
        }
    }

    #[test]
    fn ascii_prediction_modes_match_scalar_fields_errors_and_progress() {
        let long = format!("head,\"{}\",tail\n", "value".repeat(32));
        let repeated = b"head,\"value\",tail\n".repeat(8);
        let inputs = [
            b"plain,tail\n".as_slice(),
            b"\"value\"\n",
            b"\"value\",tail\n",
            b"\"value\",plain,\"other\",tail\n",
            b"a,\"value\",tail\n",
            b"a,\"value\",plain,\"other\",tail\n",
            b"\"bad\"x\n",
            b"a\"bad\n",
            b"a,\"value\",tail\"bad\n",
            b"\"a\",bad\"quote\n",
            b"\"a\",plain,\"b\",bad\"quote\n",
            b"\"a\",plain,\"bad\"x\n",
            long.as_bytes(),
            repeated.as_slice(),
        ];
        for input in inputs {
            for (prediction, prefixes, backoff, succeeded, tag) in [
                (0, true, 0, false, FormatTag::Custom),
                (1, true, 0, false, FormatTag::Custom),
                (1, true, 1, false, FormatTag::Custom),
                (1, true, 0, true, FormatTag::Custom),
                (1, false, 0, false, FormatTag::Custom),
                (0, false, 0, false, FormatTag::Custom),
                (1, true, 0, false, FormatTag::Csv),
            ] {
                let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
                settings.format_tag = tag;
                let mut fast = Engine::from_config(input, settings.clone());
                configure_prediction_parsers(&mut fast);
                fast.interior_quotes = prediction;
                fast.ascii_structural_backoff = backoff;
                fast.ascii_structural_succeeded = succeeded;
                if !prefixes {
                    fast.quoted_prefix_parser = None;
                    fast.interior_prefix_parser = None;
                    fast.interior_handoff_parser = None;
                }
                let mut scalar = Engine::from_config(input, settings);
                scalar.plain_kernel = false;
                let mut actual = RecordStorage::new();
                let mut expected = RecordStorage::new();
                let actual_result = fast.parse_owned_record_mode::<Dynamic, true>(input, &mut actual, 0, false);
                let expected_result = scalar.parse_owned_record_mode::<Dynamic, true>(input, &mut expected, 0, false);
                match (actual_result, expected_result) {
                    (Ok(()), Ok(())) => {
                        assert_eq!(fields(&actual), fields(&expected), "{input:?}");
                        assert_eq!(fast.location, scalar.location, "{input:?}");
                    }
                    (Err(actual), Err(expected)) => {
                        assert_eq!(actual.kind(), expected.kind(), "{input:?}");
                        assert_eq!(actual.location(), expected.location(), "{input:?}");
                    }
                    outcomes => {
                        panic!("prediction and scalar outcomes differ for {input:?}: {outcomes:?}")
                    }
                }
            }
        }
    }

    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    #[test]
    fn window_owned_quoted_records_fold_embedded_newlines_without_location_changes() {
        let row = format!("\"{}\nquoted \"\"word\"\"\",tail\r\n", "a".repeat(220));
        let input = row.repeat(3);
        let input = input.as_bytes();
        let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        let mut fast = Engine::from_config_windowed(input, settings.clone());
        let mut scalar = Engine::from_config_windowed(input, settings);
        scalar.plain_kernel = false;
        let mut actual = RecordStorage::new();
        let mut expected = RecordStorage::new();
        for _ in 0..3 {
            assert!(fast.read_physical_storage::<Dynamic>(input, &mut actual, false).unwrap());
            assert!(scalar.read_physical_storage::<Dynamic>(input, &mut expected, false).unwrap());
            assert_eq!(actual, expected);
            assert_eq!(fast.location(input), scalar.location(input));
        }
        let mut ascii = Engine::from_config_windowed(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        configure_prediction_parsers(&mut ascii);
        let mut output = RecordStorage::new();
        ascii
            .parse_owned_record_mode::<Dynamic, true>(input, &mut output, 0, false)
            .unwrap();
        assert_eq!(output, expected);
        #[cfg(target_arch = "x86_64")]
        let simd = fast.owned_quoted_clmul.is_some();
        #[cfg(target_arch = "aarch64")]
        let simd = true;
        if simd {
            assert_eq!(fast.folded_upto, input.len());
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn generalized_packed_records_match_scalar_values_nulls_and_errors() {
        if !default_plain_packed_available() {
            return;
        }
        let repeated_plain = b"  aaaaaaaaaaaaaaaaaaaa  ,beta,,value, ,  tail  \r\n".repeat(12);
        let inputs: &[&[u8]] = &[
            b"  aaaaaaaaaaaaaaaaaaaa  ,beta,,\\N, ,  tail  \r\n",
            b"  aaaaaaaaaaaaaaaaaaaa  ,beta,,\\N, ,  tail  \n",
            b"  aaaaaaaa\raaaaaaaaaaaa  ,beta,,\\N, ,  tail  \r\n",
            b"  aaaaaaaaaaaaaaaaaaaa  ,\"beta\",,\\N, ,  tail  \r\n",
            &repeated_plain,
        ];
        for &input in inputs {
            for nulls in [Nulls::None, Nulls::Mysql, Nulls::PostgresCsv] {
                for trim in [Whitespace::NONE, Whitespace::FIELDS.unquoted_only()] {
                    for ending in [RecordEnding::Newline, RecordEnding::CrLf] {
                        for limits in [Limits::new(4096, 1024, 64), Limits::new(4096, 4, 64)] {
                            let mut settings = ParserSettings::unheaded(
                                Dialect {
                                    record_ending: ending,
                                    ..Dialect::CSV
                                },
                                limits,
                            );
                            settings.nulls = nulls;
                            settings.trim = trim;
                            settings.format_tag = FormatTag::Custom;
                            let mut fast = Engine::from_config(input, settings.clone());
                            let mut scalar = Engine::from_config(input, settings);
                            scalar.plain_kernel = false;
                            scalar.batched_plain = false;
                            let mut actual = RecordStorage::new();
                            let mut expected = RecordStorage::new();
                            let left = fast.read_physical_storage::<Dynamic>(input, &mut actual, false);
                            let right = scalar.read_physical_storage::<Dynamic>(input, &mut expected, false);
                            assert_eq!(
                                left.as_ref().map_err(|error| (error.kind(), error.location())),
                                right.as_ref().map_err(|error| (error.kind(), error.location())),
                                "input={input:?}, nulls={nulls:?}, trim={trim:?}, ending={ending:?}, limits={limits:?}",
                            );
                            if left.is_ok() {
                                assert_eq!(actual.iter().collect::<Vec<_>>(), expected.iter().collect::<Vec<_>>());
                                for index in 0..actual.len() {
                                    assert_eq!(actual.is_null(index), expected.is_null(index));
                                }
                                assert_eq!(actual.byte_range(), expected.byte_range());
                                assert_eq!(actual.index(), expected.index());
                            }
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn packed_owned_plain_fast_path_reports_exact_progress() {
        if !default_plain_packed_available() {
            return;
        }
        let record = b"a,b\n";
        let mut input = record.to_vec();
        input.resize(32, b'x');
        let mut engine = Engine::from_config(&input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut output = RecordStorage::new();

        engine.batched_plain = false;
        assert_eq!(engine.try_parse_batched_owned_plain::<b',', false>(&input, &mut output, 0), None);
        assert_eq!(engine.location, 0);

        engine.batched_plain = true;
        assert_eq!(
            engine.try_parse_batched_owned_plain::<b',', false>(&input, &mut output, 0),
            Some(true)
        );
        assert_eq!(engine.location, record.len());
        assert_eq!(fields(&output), [b"a".as_slice(), b"b".as_slice()]);
    }

    #[test]
    fn prediction_paths_match_scalar_values_and_progress() {
        // Both narrow and wide reusable storage must decode identical records.
        let plain = b"a,b,c\n";
        for capacity in [15, 16] {
            let mut fast = Engine::from_config(plain, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            let mut scalar = Engine::from_config(plain, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            scalar.plain_kernel = false;
            let mut actual = RecordStorage::with_capacity(capacity, 16);
            let mut expected = RecordStorage::new();
            fast.parse_owned_record::<Dynamic>(plain, &mut actual, 0, false)
                .expect("plain record parses");
            scalar
                .parse_owned_record::<Dynamic>(plain, &mut expected, 0, false)
                .expect("scalar plain record parses");
            assert_eq!(fields(&actual), fields(&expected));
            assert_eq!(fast.location, scalar.location);
        }

        // Compare first interior-quote handoff, subsequent predicted interior
        // rows, leading-quoted rows, and a trailing plain row against scalar.
        let stream = b"a,\"b\",c\nd,\"e\",f\n\"g\"\nh,i,j\n";
        let mut fast = Engine::from_config(stream, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        configure_prediction_parsers(&mut fast);
        fast.interior_prefix_parser = None;
        let mut scalar = Engine::from_config(stream, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        scalar.plain_kernel = false;
        let mut actual = RecordStorage::new();
        let mut expected = RecordStorage::new();
        while fast.location < stream.len() {
            let start = fast.location;
            actual.clear_fields();
            expected.clear_fields();
            fast.parse_owned_record::<Dynamic>(stream, &mut actual, start, false)
                .expect("fast prediction path parses row");
            scalar
                .parse_owned_record::<Dynamic>(stream, &mut expected, start, false)
                .expect("scalar path parses row");
            assert_eq!(fields(&actual), fields(&expected));
            assert_eq!(fast.location, scalar.location);
        }
        assert_eq!(fast.location, stream.len());
    }

    #[test]
    fn repeated_interior_quotes_mark_mysql_nulls_without_enabling_native_prefix_parsers() {
        let input = b"\"a\",\\N,\"c\",d\n";
        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        settings.nulls = Nulls::Mysql;
        let mut engine = Engine::from_config(input, settings);
        assert!(engine.owned_parser.is_none());
        assert!(engine.quoted_prefix_parser.is_none());
        assert!(engine.interior_prefix_parser.is_none());
        let mut output = RecordStorage::new();

        engine
            .parse_owned_record::<Dynamic>(input, &mut output, 0, false)
            .expect("valid alternating quoted record");

        assert_eq!(engine.location, input.len());
        assert_eq!(
            fields(&output),
            [b"a".as_slice(), b"".as_slice(), b"c".as_slice(), b"d".as_slice(),]
        );
        assert_eq!(output.is_null(0), Some(false));
        assert_eq!(output.is_null(1), Some(true));
        assert_eq!(output.is_null(2), Some(false));

        let leading = b"\"a\",\\N\n";
        let mut leading_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        leading_settings.nulls = Nulls::Mysql;
        let mut leading_engine = Engine::from_config(leading, leading_settings);
        let mut leading_output = RecordStorage::new();
        leading_engine
            .parse_owned_record::<Dynamic>(leading, &mut leading_output, 0, false)
            .expect("the plain tail after a quoted head is valid");
        assert_eq!(fields(&leading_output), [b"a".as_slice(), b"".as_slice()]);
        assert_eq!(leading_output.is_null(1), Some(true));
        let interior = b"a,\"b\",\\N\n";
        let mut interior_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        interior_settings.nulls = Nulls::Mysql;
        let mut interior_engine = Engine::from_config(interior, interior_settings);
        let mut interior_output = RecordStorage::new();
        interior_engine
            .parse_owned_record::<Dynamic>(interior, &mut interior_output, 0, false)
            .expect("the predicted interior quoted field and plain tail are valid");
        assert_eq!(fields(&interior_output), [b"a".as_slice(), b"b".as_slice(), b"".as_slice()]);
        assert_eq!(interior_output.is_null(2), Some(true));
    }

    #[test]
    fn a_predicted_plain_prefix_preserves_an_unexpected_quote_error() {
        let input = b"a\"bad\n";
        for whole_record in [false, true] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
            configure_prediction_parsers(&mut engine);
            engine.interior_quotes = 1;
            let mut output = RecordStorage::new();
            let error = if whole_record {
                engine.parse_owned_record_mode::<Dynamic, true>(input, &mut output, 0, false)
            } else {
                assert!(!engine.parse_owned_interior_prefix(input, &mut output, 0).unwrap());
                assert_eq!(engine.location, 0);
                assert!(output.is_empty());
                engine.parse_owned_record_scalar::<Dynamic>(input, &mut output, 0, false)
            }
            .expect_err("the quote is inside an unquoted field");
            assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
            assert_eq!(error.location().byte, 1);
            assert_eq!(error.location().field, 0);
        }
    }

    #[test]
    fn interior_prefix_field_count_errors_report_the_concrete_actual_count() {
        let input = b"a,\"b\",c\n";
        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        settings.field_count = FieldCount::Exact(2);
        let mut engine = Engine::from_config(input, settings);
        configure_prediction_parsers(&mut engine);
        engine.interior_quotes = 2;
        let mut output = RecordStorage::new();

        let error = engine
            .parse_owned_record::<Dynamic>(input, &mut output, 0, false)
            .expect_err("three fields violate the exact count of two");
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 3 });

        let repeated = b"a,\"b\",c,\"d\",e\n";
        let mut repeated_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        repeated_settings.field_count = FieldCount::Exact(4);
        let mut repeated_engine = Engine::from_config(repeated, repeated_settings);
        configure_prediction_parsers(&mut repeated_engine);
        repeated_engine.interior_quotes = 2;
        let mut repeated_output = RecordStorage::new();
        let error = repeated_engine
            .parse_owned_record::<Dynamic>(repeated, &mut repeated_output, 0, false)
            .expect_err("five fields violate the exact count of four");
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 4, actual: 5 });
        assert!(repeated_engine.interior_prefix_parser.is_none());

        let nullable = b"a,\"b\",\\N,\"d\",e\n";
        let mut nullable_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        nullable_settings.nulls = Nulls::Mysql;
        let mut nullable_engine = Engine::from_config(nullable, nullable_settings);
        let mut nullable_output = RecordStorage::new();
        nullable_engine
            .parse_owned_record::<Dynamic>(nullable, &mut nullable_output, 0, false)
            .expect("the predicted multi-quote record is valid");
        assert_eq!(nullable_output.is_null(2), Some(true));

        let malformed = b"a,\"b\",\\N,\"bad\"x";
        let mut malformed_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        malformed_settings.nulls = Nulls::Mysql;
        let mut malformed_engine = Engine::from_config(malformed, malformed_settings);
        let mut malformed_output = RecordStorage::new();
        let error = malformed_engine
            .parse_owned_record::<Dynamic>(malformed, &mut malformed_output, 0, false)
            .expect_err("the malformed MySQL-null record uses the scalar parser");
        assert_eq!(error.kind(), ErrorKind::UnexpectedByteAfterQuote(b'x'));
        assert_eq!(malformed_output.is_null(2), Some(true));
    }

    #[test]
    fn quoted_resume_window_obeys_both_sides_of_the_record_limit() {
        let exact = b"xx\"a\"\n";
        let mut exact_engine = Engine::from_config(exact, ParserSettings::unheaded(Dialect::default(), Limits::new(4, 100, 10)));
        configure_prediction_parsers(&mut exact_engine);
        exact_engine.location = 2;
        assert_eq!(exact_engine.owned_resume_window(exact, 2, 4), Some(&exact[2..6]));
        exact_engine.location = 6;
        assert_eq!(exact_engine.owned_resume_window(exact, 2, 4), None);
        exact_engine.location = 7;
        assert_eq!(exact_engine.owned_resume_window(exact, 2, 4), None);
        exact_engine.location = 2;
        let mut exact_output = RecordStorage::new();
        assert!(
            !exact_engine
                .resume_owned_after_interior_quote(exact, &mut exact_output, 2)
                .expect("custom limits disable the unchecked whole-record parser")
        );
        assert_eq!(exact_engine.location, 2);
        assert!(exact_output.is_empty());
        exact_engine
            .parse_owned_record::<Dynamic>(exact, &mut exact_output, 2, false)
            .expect("the scalar parser accepts an exact record window");
        assert_eq!(exact_engine.location, exact.len());
        assert_eq!(exact_output.get(0), Some(&b"a"[..]));

        let over = b"xx\"abc\"";
        let mut over_engine = Engine::from_config(over, ParserSettings::unheaded(Dialect::default(), Limits::new(4, 100, 10)));
        configure_prediction_parsers(&mut over_engine);
        over_engine.location = 2;
        assert_eq!(over_engine.owned_resume_window(over, 2, 4), Some(&over[2..6]));
        let mut over_output = RecordStorage::new();
        assert!(
            !over_engine
                .resume_owned_after_interior_quote(over, &mut over_output, 2)
                .expect("the over-limit closing quote is outside the parser window")
        );
        assert_eq!(over_engine.location, 2);
        assert!(over_output.is_empty());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the test checks a long run of boundary cases, each with its own setup"
    )]
    fn every_owned_path_measures_record_limits_from_the_original_start() {
        let unquoted_quote = b"xx\"ab\"\n";
        let mut unquoted_quote_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(4, 100, 10));
        unquoted_quote_settings.syntax = Syntax::Compatible(Recovery::NONE.without(Recovery::QUOTING));
        let mut unquoted_quote_engine = Engine::from_config(unquoted_quote, unquoted_quote_settings);
        unquoted_quote_engine.plain_kernel = false;
        unquoted_quote_engine.location = 2;
        let mut unquoted_quote_output = RecordStorage::new();
        let error = unquoted_quote_engine
            .parse_owned_record::<Dynamic>(unquoted_quote, &mut unquoted_quote_output, 2, false)
            .expect_err("a literal leading quote cannot move the record origin");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 4 }, 7, 1);

        let leading_repeated = b"xx\"a\",b,\"c\",d\n";
        let mut leading_repeated_engine = Engine::from_config(
            leading_repeated,
            ParserSettings::unheaded(Dialect::default(), Limits::new(11, 100, 10)),
        );
        configure_prediction_parsers(&mut leading_repeated_engine);
        leading_repeated_engine.location = 2;
        let mut leading_repeated_output = RecordStorage::new();
        let error = leading_repeated_engine
            .parse_owned_record::<Dynamic>(leading_repeated, &mut leading_repeated_output, 2, false)
            .expect_err("the second quoted field cannot move the record origin");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 11 }, 14, 4);

        let quoted_tail = b"xx\"a\",b\n";
        let mut quoted_tail_engine =
            Engine::from_config(quoted_tail, ParserSettings::unheaded(Dialect::default(), Limits::new(5, 100, 10)));
        configure_prediction_parsers(&mut quoted_tail_engine);
        quoted_tail_engine.location = 2;
        let mut quoted_tail_output = RecordStorage::new();
        let error = quoted_tail_engine
            .parse_owned_record::<Dynamic>(quoted_tail, &mut quoted_tail_output, 2, false)
            .expect_err("the quoted-head plain tail is six bytes long");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 5 }, 8, 2);

        let interior = b"xxa,\"b\",c\n";
        let mut interior_engine = Engine::from_config(interior, ParserSettings::unheaded(Dialect::default(), Limits::new(7, 100, 10)));
        configure_prediction_parsers(&mut interior_engine);
        interior_engine.location = 2;
        let mut interior_output = RecordStorage::new();
        let error = interior_engine
            .parse_owned_record::<Dynamic>(interior, &mut interior_output, 2, false)
            .expect_err("the interior-quote record is eight bytes long");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 7 }, 10, 3);

        let mut predicted_interior = Engine::from_config(interior, ParserSettings::unheaded(Dialect::default(), Limits::new(7, 100, 10)));
        configure_prediction_parsers(&mut predicted_interior);
        predicted_interior.interior_quotes = 1;
        predicted_interior.location = 2;
        let mut predicted_interior_output = RecordStorage::new();
        let error = predicted_interior
            .parse_owned_record::<Dynamic>(interior, &mut predicted_interior_output, 2, false)
            .expect_err("the predicted plain tail cannot move the record origin");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 7 }, 10, 3);

        let repeated_interior = b"xxa,\"b\",c,\"d\",e\n";
        let mut repeated_interior_engine = Engine::from_config(
            repeated_interior,
            ParserSettings::unheaded(Dialect::default(), Limits::new(13, 100, 10)),
        );
        configure_prediction_parsers(&mut repeated_interior_engine);
        repeated_interior_engine.interior_quotes = 1;
        repeated_interior_engine.location = 2;
        let mut repeated_interior_output = RecordStorage::new();
        let error = repeated_interior_engine
            .parse_owned_record::<Dynamic>(repeated_interior, &mut repeated_interior_output, 2, false)
            .expect_err("a resumed second quote cannot move the record origin");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 13 }, 16, 5);

        let mut direct_resume = Engine::from_config(quoted_tail, ParserSettings::unheaded(Dialect::default(), Limits::new(5, 100, 10)));
        configure_prediction_parsers(&mut direct_resume);
        direct_resume.location = 2;
        let mut direct_resume_output = RecordStorage::new();
        assert!(
            !direct_resume
                .resume_owned_after_interior_quote(quoted_tail, &mut direct_resume_output, 2)
                .expect("custom limits disable the unchecked whole-record parser")
        );
        let error = direct_resume
            .parse_owned_record::<Dynamic>(quoted_tail, &mut direct_resume_output, 2, false)
            .expect_err("the resumed quoted-head record is six bytes long");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 5 }, 8, 2);

        for (input, quoted) in [(&b"xxabc\n"[..], false), (&b"xx\"a\"\n"[..], true)] {
            let mut general = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            general.plain_kernel = false;
            general.limits = Limits::new(3, 100, 10);
            general.location = 2;
            let mut output = RecordStorage::new();
            let error = general
                .parse_owned_record::<Dynamic>(input, &mut output, 2, false)
                .expect_err("the general owned path is four bytes long");
            assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 3 }, 6, 1);
            assert_eq!(output.get(0), Some(if quoted { b"a".as_slice() } else { b"abc".as_slice() }));
        }

        let spaced = b"xxa,   b\n";
        let mut spaced_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 10));
        spaced_settings.skip_initial_space = true;
        let mut spaced_engine = Engine::from_config(spaced, spaced_settings);
        spaced_engine.plain_kernel = false;
        spaced_engine.location = 2;
        let mut spaced_output = RecordStorage::new();
        let error = spaced_engine
            .parse_owned_record::<Dynamic>(spaced, &mut spaced_output, 2, false)
            .expect_err("delimiter spaces remain measured from the original record start");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 3 }, 6, 1);

        let wide = b"xxa,b\n";
        let mut wide_engine = Engine::from_config(wide, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        wide_engine.owned_parser = None;
        wide_engine.batched_plain_unchecked = false;
        wide_engine.limits = Limits::new(3, 100, 10);
        wide_engine.location = 2;
        let mut wide_output = RecordStorage::with_capacity(16, 16);
        let error = wide_engine
            .try_parse_owned_plain::<Dynamic>(wide, &mut wide_output, 2)
            .expect_err("wide reusable storage still measures from byte two");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 3 }, 6, 2);
    }

    #[test]
    fn failed_quoted_resume_restores_exact_storage_and_location() {
        let input = b"xx\"bad\"x";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        configure_prediction_parsers(&mut engine);
        engine.location = 2;
        let mut output = RecordStorage::new();
        output.append_field(b"settled");

        assert!(
            !engine
                .resume_owned_after_interior_quote(input, &mut output, 2)
                .expect("malformed quoted field falls back")
        );
        assert_eq!(engine.location, 2);
        assert_eq!(fields(&output), [b"settled".as_slice()]);
    }

    #[test]
    fn structural_plain_kernel_reports_exact_empty_runs_and_limit_errors() {
        let exact = b"xxa,,,\n";
        let mut exact_engine = Engine::from_config(exact, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 4)));
        exact_engine.owned_parser = None;
        let mut exact_output = RecordStorage::new();
        assert!(
            exact_engine
                .try_parse_owned_plain_from::<Dynamic>(exact, &mut exact_output, 2, 2)
                .expect("the exact field limit is accepted")
        );
        assert_eq!(
            fields(&exact_output),
            [b"a".as_slice(), b"".as_slice(), b"".as_slice(), b"".as_slice(),]
        );
        assert_eq!(exact_engine.location, exact.len());

        let separated = b"xxa,b\n";
        let mut separated_engine = Engine::from_config(separated, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        separated_engine.owned_parser = None;
        let mut separated_output = RecordStorage::new();
        assert!(
            separated_engine
                .try_parse_owned_plain_from::<Dynamic>(separated, &mut separated_output, 2, 2)
                .expect("a single delimiter separates both exact fields")
        );
        assert_eq!(fields(&separated_output), [b"a".as_slice(), b"b".as_slice()]);

        let mut limited = Engine::from_config(exact, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 2)));
        limited.owned_parser = None;
        let mut limited_output = RecordStorage::new();
        let error = limited
            .try_parse_owned_plain_from::<Dynamic>(exact, &mut limited_output, 2, 2)
            .expect_err("the delimiter run creates one field too many");
        assert_owned_error(&error, ErrorKind::TooManyFields { limit: 2 }, 5, 2);

        let equality = b"xxa,,,z\n";
        let mut equality_engine = Engine::from_config(equality, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 3)));
        equality_engine.owned_parser = None;
        let mut equality_output = RecordStorage::new();
        let error = equality_engine
            .try_parse_owned_plain_from::<Dynamic>(equality, &mut equality_output, 2, 2)
            .expect_err("the field after an exactly fitting delimiter run is too many");
        assert_owned_error(&error, ErrorKind::TooManyFields { limit: 3 }, 7, 3);

        let terminated = b"xxa,b\n";
        let mut record_limited = Engine::from_config(terminated, ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 10)));
        record_limited.owned_parser = None;
        let mut record_output = RecordStorage::new();
        let error = record_limited
            .try_parse_owned_plain_from::<Dynamic>(terminated, &mut record_output, 2, 2)
            .expect_err("the terminator crosses the record limit");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 3 }, 6, 2);

        let eof = b"xxa,b";
        let mut eof_limited = Engine::from_config(eof, ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 10)));
        eof_limited.owned_parser = None;
        let mut eof_output = RecordStorage::new();
        let error = eof_limited
            .try_parse_owned_plain_from::<Dynamic>(eof, &mut eof_output, 2, 2)
            .expect_err("EOF crosses the record limit");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 2 }, 5, 2);

        let truncated = b"xxabcdef";
        let mut truncated_engine = Engine::from_config(truncated, ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 10)));
        truncated_engine.owned_parser = None;
        let mut truncated_output = RecordStorage::new();
        let error = truncated_engine
            .try_parse_owned_plain_from::<Dynamic>(truncated, &mut truncated_output, 2, 2)
            .expect_err("the scan window ends before the input");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 3 }, 6, 0);
    }

    #[test]
    fn owned_null_and_field_push_helpers_preserve_exact_metadata() {
        let mut none_engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        none_engine.nulls = Nulls::None;
        let mut none_output = RecordStorage::new();
        none_output.append_field(b"");
        none_engine.mark_owned_nulls::<Dynamic>(&mut none_output, false);
        assert!(!none_output.null_aware());
        assert_eq!(none_output.is_null(0), Some(false));

        none_engine.nulls = Nulls::PostgresCsv;
        let mut header_output = RecordStorage::new();
        header_output.append_field(b"");
        none_engine.mark_owned_nulls::<Dynamic>(&mut header_output, true);
        assert!(!header_output.null_aware());
        assert_eq!(header_output.is_null(0), Some(false));

        let input = b"\\N";
        let limited = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 1)));
        let mut full = RecordStorage::new();
        full.append_field(b"first");
        let error = limited
            .push_owned_unquoted(input, &mut full, 0..2, 2, Nulls::Mysql)
            .expect_err("the NULL field would exceed the field-count limit");
        assert_owned_error(&error, ErrorKind::TooManyFields { limit: 1 }, 2, 1);

        let direct = b"abcd";
        let direct_limited = Engine::from_config(direct, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 3, 10)));
        let mut direct_output = RecordStorage::new();
        let error = direct_limited
            .push_owned_unquoted(direct, &mut direct_output, 0..4, 4, Nulls::None)
            .expect_err("the helper reports the supplied field boundary");
        assert_owned_error(&error, ErrorKind::FieldTooLarge { limit: 3 }, 4, 0);

        let too_long = b"xxabcd\n";
        let mut unquoted = Engine::from_config(too_long, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 3, 10)));
        unquoted.location = 2;
        let mut unquoted_output = RecordStorage::new();
        let error = unquoted
            .parse_owned_unquoted_field(too_long, &mut unquoted_output, 2, false)
            .expect_err("four bytes exceed the field limit");
        assert_owned_error(&error, ErrorKind::FieldTooLarge { limit: 3 }, 6, 0);

        let scan_bound = b"xxabcde";
        let mut scan_bound_engine = Engine::from_config(scan_bound, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 3, 10)));
        scan_bound_engine.location = 2;
        let mut scan_bound_output = RecordStorage::new();
        let error = scan_bound_engine
            .parse_owned_unquoted_field(scan_bound, &mut scan_bound_output, 2, false)
            .expect_err("the scan ends exactly one byte past the field limit");
        assert_owned_error(&error, ErrorKind::FieldTooLarge { limit: 3 }, 6, 0);

        let null_boundary = b"xx\\N,\n";
        let mut null_boundary_engine = Engine::from_config(
            null_boundary,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 0)),
        );
        null_boundary_engine.nulls = Nulls::Mysql;
        null_boundary_engine.location = 2;
        let mut null_boundary_output = RecordStorage::new();
        let error = null_boundary_engine
            .parse_owned_unquoted_field(null_boundary, &mut null_boundary_output, 2, false)
            .expect_err("the NULL field reports its delimiter boundary");
        assert_owned_error(&error, ErrorKind::TooManyFields { limit: 0 }, 4, 0);

        let unexpected = b"xxa\"b\n";
        let mut quote_engine = Engine::from_config(unexpected, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        quote_engine.location = 2;
        let mut quote_output = RecordStorage::new();
        quote_output.append_field(b"settled");
        let error = quote_engine
            .parse_owned_unquoted_field(unexpected, &mut quote_output, 2, false)
            .expect_err("an interior quote is invalid in strict CSV");
        assert_owned_error(&error, ErrorKind::UnexpectedQuote, 3, 1);

        let header = b"\\N\n";
        let mut header_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        header_settings.nulls = Nulls::Mysql;
        let mut header_engine = Engine::from_config(header, header_settings);
        header_engine.plain_kernel = false;
        let mut header_output = RecordStorage::new();
        header_engine
            .parse_owned_record::<Dynamic>(header, &mut header_output, 0, true)
            .expect("headers never apply the NULL policy");
        assert_eq!(header_output.get(0), Some(&b"\\N"[..]));
        assert_eq!(header_output.is_null(0), Some(false));
    }

    #[test]
    fn quoted_field_errors_and_finishes_report_exact_metadata() {
        let full = b"xx\"a\"\n";
        let mut full_engine = Engine::from_config(full, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 1)));
        full_engine.location = 2;
        let mut full_output = RecordStorage::new();
        full_output.append_field(b"settled");
        let error = full_engine
            .parse_owned_quoted_field(full, &mut full_output, 2)
            .expect_err("the quoted field exceeds the field-count limit");
        assert_owned_error(&error, ErrorKind::TooManyFields { limit: 1 }, 2, 1);

        let input = b"xx\"abc";
        let mut unterminated = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 3, 10)));
        unterminated.location = 2;
        let mut output = RecordStorage::new();
        let error = unterminated
            .parse_owned_quoted_field(input, &mut output, 2)
            .expect_err("the closing quote is missing");
        assert_owned_error(&error, ErrorKind::UnterminatedQuotedField, 6, 0);

        let escaped_to_edge = b"xx\"a\"\"";
        let mut edge = Engine::from_config(
            escaped_to_edge,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 2, 10)),
        );
        edge.location = 2;
        let mut edge_output = RecordStorage::new();
        edge_output.append_field(b"settled");
        let error = edge
            .parse_owned_quoted_field(escaped_to_edge, &mut edge_output, 2)
            .expect_err("the doubled quote crosses the field limit at the scan edge");
        assert_owned_error(&error, ErrorKind::FieldTooLarge { limit: 2 }, 6, 1);

        let mut exact_edge = Engine::from_config(
            escaped_to_edge,
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 3, 10)),
        );
        exact_edge.location = 2;
        let mut exact_edge_output = RecordStorage::new();
        exact_edge_output.append_field(b"settled");
        let error = exact_edge
            .parse_owned_quoted_field(escaped_to_edge, &mut exact_edge_output, 2)
            .expect_err("the exact raw-byte boundary remains an unterminated field");
        assert_owned_error(&error, ErrorKind::UnterminatedQuotedField, 6, 1);

        let invalid = b"xx\"a\\x\"\n";
        let dialect = Dialect {
            escape: Escape::Backslash(b'\\'),
            ..Dialect::default()
        };
        let mut invalid_engine = Engine::from_config(invalid, ParserSettings::unheaded(dialect, Limits::DEFAULT));
        invalid_engine.location = 2;
        let mut invalid_output = RecordStorage::new();
        invalid_output.append_field(b"settled");
        let error = invalid_engine
            .parse_owned_quoted_field(invalid, &mut invalid_output, 2)
            .expect_err("x is not a compatible backslash escape");
        assert_owned_error(&error, ErrorKind::InvalidEscape(b'x'), 5, 1);

        for (input, after_quote, expected_byte) in [(&b"xx\"a\""[..], 5, 5), (&b"xx\"a\"\n"[..], 5, 6), (&b"xx\"a\"\r\n"[..], 5, 7)] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(2, 100, 10)));
            let error = engine
                .finish_owned_quoted_field(input, 5, 2, after_quote)
                .expect_err("the finished field crosses the record limit");
            assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 2 }, expected_byte, 5);
        }

        let crlf_boundary = b"xx\"a\"\r\n";
        let mut crlf_boundary_engine =
            Engine::from_config(crlf_boundary, ParserSettings::unheaded(Dialect::default(), Limits::new(4, 100, 10)));
        let error = crlf_boundary_engine
            .finish_owned_quoted_field(crlf_boundary, 1, 2, 5)
            .expect_err("the CRLF crosses the record limit by exactly one byte");
        assert_owned_error(&error, ErrorKind::RecordTooLarge { limit: 4 }, 7, 1);
    }

    #[test]
    fn structural_field_push_reports_the_supplied_error_offset() {
        let input = b"xxab";
        let engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(100, 1, 10)));
        let mut output = RecordStorage::new();
        output.append_field(b"settled");
        let error = engine
            .push_owned_field(input, &mut output, 2..4, 7)
            .expect_err("the two-byte field exceeds the limit");
        assert_owned_error(&error, ErrorKind::FieldTooLarge { limit: 1 }, 7, 1);
    }

    #[test]
    fn owned_plain_and_null_limits_reject_overflows() {
        // Wide field capacity exercises the short-field monomorphization.
        let input = b"a,b,c\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut storage = RecordStorage::new();
        storage.reserve(20, 100);
        engine.parse_owned_record::<Dynamic>(input, &mut storage, 0, false).unwrap();
        assert_eq!(fields(&storage), [b"a".as_slice(), b"b", b"c"]);

        // TooManyFields in an empty delimiter run.
        let mut engine = Engine::from_config(b",,,,\n", ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 2)));
        assert_eq!(
            engine
                .parse_owned_record::<Dynamic>(b",,,,\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::TooManyFields { limit: 2 }
        );

        // TooManyFields with PostgresCsv NULLs.
        let mut settings = ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 1));
        settings.nulls = Nulls::PostgresCsv;
        let mut engine = Engine::from_config(b",\n", settings);
        assert_eq!(
            engine
                .parse_owned_record::<Dynamic>(b",\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::TooManyFields { limit: 1 }
        );

        // MySQL NULL marking and field-count overflow.
        let mut storage = RecordStorage::new();
        storage.append_field(b"\\N");
        storage.append_field(b"regular");
        let mut engine = Engine::from_config(b"\\N,regular\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        engine.nulls = Nulls::Mysql;
        engine.mark_owned_nulls::<Dynamic>(&mut storage, false);
        assert_eq!(storage.is_null(0), Some(true));
        assert_eq!(storage.is_null(1), Some(false));

        let mut full = RecordStorage::new();
        full.append_field(b"f1");
        let limited = Engine::from_config(b"\\N\n", ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 1)));
        assert_eq!(
            limited
                .push_owned_unquoted(b"\\N\n", &mut full, 0..2, 0, Nulls::Mysql)
                .unwrap_err()
                .kind(),
            ErrorKind::TooManyFields { limit: 1 }
        );

        // Header rows parse unquoted fields without marking NULLs.
        let mut hdr_engine = Engine::from_config(b"col1,col2\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        let mut hdr_storage = RecordStorage::new();
        hdr_engine
            .parse_owned_record::<Dynamic>(b"col1,col2\n", &mut hdr_storage, 0, true)
            .unwrap();
        assert_eq!(fields(&hdr_storage), [b"col1".as_slice(), b"col2"]);

        let mut null_hdr_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        null_hdr_settings.nulls = Nulls::PostgresCsv;
        let mut null_hdr_eng = Engine::from_config(b"col1,col2\n", null_hdr_settings);
        null_hdr_eng.syntax = Syntax::Compatible(Recovery::NONE.without(Recovery::QUOTING));
        let mut null_hdr_store = RecordStorage::new();
        null_hdr_eng
            .parse_owned_record::<Dynamic>(b"col1,col2\n", &mut null_hdr_store, 0, true)
            .unwrap();
        assert_eq!(fields(&null_hdr_store), [b"col1".as_slice(), b"col2"]);
    }

    #[test]
    fn owned_unquoted_record_and_field_limits_across_dialects() {
        // Record and field limits across unquoted CSV/TSV delimiter, CRLF, and EOF paths.
        for (input, dialect, limits, expected) in [
            (
                b"a,b,c\n".as_slice(),
                Dialect::CSV,
                Limits::new(3, 10, 10),
                ErrorKind::RecordTooLarge { limit: 3 },
            ),
            (
                b"ab\r\n",
                Dialect::CSV,
                Limits::new(2, 100, 10),
                ErrorKind::RecordTooLarge { limit: 2 },
            ),
            (
                b"toolong,b\n",
                Dialect::TSV,
                Limits::new(100, 3, 10),
                ErrorKind::FieldTooLarge { limit: 3 },
            ),
            (
                b"toolong",
                Dialect::TSV,
                Limits::new(100, 3, 10),
                ErrorKind::FieldTooLarge { limit: 3 },
            ),
        ] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(dialect, limits));
            let err = if dialect == Dialect::CSV && limits.max_record_bytes == 3 {
                engine
                    .parse_owned_record::<Csv>(input, &mut RecordStorage::new(), 0, false)
                    .unwrap_err()
            } else {
                engine
                    .parse_owned_record::<Dynamic>(input, &mut RecordStorage::new(), 0, false)
                    .unwrap_err()
            };
            assert_eq!(err.kind(), expected);
        }

        // Unquoted scalar field limit errors with quoting disabled (terminator and EOF).
        for input in [b"toolongfieldhere\n".as_slice(), b"toolongfieldwithoutending", b"toolong\n"] {
            let limit = if input == b"toolongfieldwithoutending" { 5 } else { 3 };
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(100, limit, 10)));
            engine.syntax = Syntax::Compatible(Recovery::NONE.without(Recovery::QUOTING));
            let err = if input == b"toolong\n" {
                engine
                    .parse_owned_record::<Dynamic>(input, &mut RecordStorage::new(), 0, false)
                    .unwrap_err()
            } else {
                engine
                    .parse_owned_unquoted_field(input, &mut RecordStorage::new(), 0, false)
                    .unwrap_err()
            };
            assert_eq!(err.kind(), ErrorKind::FieldTooLarge { limit });
        }
    }

    #[test]
    fn owned_quoted_field_errors_and_endings() {
        // Field-count overflow before opening a quoted field.
        let mut storage = RecordStorage::new();
        storage.append_field(b"f1");
        let mut engine = Engine::from_config(
            b"\"abc\",\n",
            ParserSettings::unheaded(Dialect::default(), Limits::new(100, 100, 1)),
        );
        assert_eq!(
            engine.parse_owned_quoted_field(b"\"abc\",\n", &mut storage, 0).unwrap_err().kind(),
            ErrorKind::TooManyFields { limit: 1 }
        );

        // Field-byte overflow on plain and doubled-quote contents.
        for (input, limit) in [(b"\"abc\"\n".as_slice(), 2), (b"\"a\"\"b\"\"c\"\n", 3)] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(100, limit, 10)));
            assert_eq!(
                engine
                    .parse_owned_quoted_field(input, &mut RecordStorage::new(), 0)
                    .unwrap_err()
                    .kind(),
                ErrorKind::FieldTooLarge { limit }
            );
        }

        // Invalid backslash escape inside a quoted field.
        let dialect = Dialect {
            escape: Escape::Backslash(b'\\'),
            ..Dialect::default()
        };
        let mut engine = Engine::from_config(b"\"invalid \\x escape\"\n", ParserSettings::unheaded(dialect, Limits::DEFAULT));
        assert_eq!(
            engine
                .parse_owned_quoted_field(b"\"invalid \\x escape\"\n", &mut RecordStorage::new(), 0)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidEscape(b'x')
        );

        // Quoted field finishing cleanly at EOF and CRLF.
        for input in [b"\"abc\"".as_slice(), b"\"abc\"\r\n"] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            let mut storage = RecordStorage::new();
            assert_eq!(
                engine.parse_owned_quoted_field(input, &mut storage, 0).unwrap(),
                ControlFlow::Break(())
            );
            assert_eq!(fields(&storage), [b"abc".as_slice()]);
        }

        // Quoted field exceeding record limit at EOF and CRLF (direct and via parse_owned_record).
        for (input, limit, direct) in [
            (b"\"toolong\"".as_slice(), 3, true),
            (b"\"toolong\"\r\n", 3, true),
            (b"\"abc\"", 2, false),
            (b"\"abc\"\r\n", 2, false),
        ] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(limit, 100, 10)));
            let err = if direct {
                engine.parse_owned_quoted_field(input, &mut RecordStorage::new(), 0).unwrap_err()
            } else {
                engine
                    .parse_owned_record::<Dynamic>(input, &mut RecordStorage::new(), 0, false)
                    .unwrap_err()
            };
            assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit });
        }
    }

    #[test]
    fn owned_interior_prefix_and_resume_fallback_paths() {
        // Alternating quoted/plain rows and fully quoted rows.
        for (input, expected) in [
            (b"\"foo\",bar,\"baz\"\n".as_slice(), vec![b"foo".as_slice(), b"bar", b"baz"]),
            (b"\"a\",\"b\"\n", vec![b"a".as_slice(), b"b"]),
            (
                b"\"head\",plain,\"second\",tail\n",
                vec![b"head".as_slice(), b"plain", b"second", b"tail"],
            ),
        ] {
            let mut dyn_engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            let mut dyn_storage = RecordStorage::new();
            dyn_engine.parse_owned_record::<Dynamic>(input, &mut dyn_storage, 0, false).unwrap();
            assert_eq!(fields(&dyn_storage), expected);

            let mut csv_engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            let mut csv_storage = RecordStorage::new();
            csv_engine.parse_owned_record::<Csv>(input, &mut csv_storage, 0, false).unwrap();
            assert_eq!(fields(&csv_storage), expected);
        }

        // Resume past window end, without a quoted_prefix_parser, malformed tail, and valid multi-quote tail.
        let mut past_end = Engine::from_config(
            b"\"foo\",bar,\"baz\"\n",
            ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT),
        );
        past_end.location = 100;
        assert!(
            !past_end
                .resume_owned_after_interior_quote(b"\"foo\",bar,\"baz\"\n", &mut RecordStorage::new(), 0)
                .unwrap()
        );

        let custom_dialect = Dialect {
            quote: b'#',
            ..Dialect::default()
        };
        let mut no_prefix = Engine::from_config(b"#abc#\n", ParserSettings::unheaded(custom_dialect, Limits::DEFAULT));
        assert!(
            !no_prefix
                .resume_owned_after_interior_quote(b"#abc#\n", &mut RecordStorage::new(), 0)
                .unwrap()
        );

        let mut mal_tail = Engine::from_config(
            b"head,\"bad\"x,tail\n",
            ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT),
        );
        mal_tail.location = 5;
        assert!(
            !mal_tail
                .resume_owned_after_interior_quote(b"head,\"bad\"x,tail\n", &mut RecordStorage::new(), 0)
                .unwrap()
        );

        let multi_q = b"\"first\",plain,\"second\",tail,\"third\",end\n";
        let mut multi_engine = Engine::from_config(multi_q, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        multi_engine.location = 14;
        let mut multi_storage = RecordStorage::new();
        multi_storage.append_field(b"first");
        multi_storage.append_field(b"plain");
        assert!(
            multi_engine
                .resume_owned_after_interior_quote(multi_q, &mut multi_storage, 0)
                .unwrap()
        );
        assert_eq!(
            fields(&multi_storage),
            [b"first".as_slice(), b"plain", b"second", b"tail", b"third", b"end"]
        );

        // parse_owned_interior_prefix with owned_parser fallback, no parser, and malformed inputs.
        let mut with_owned = Engine::from_config(b"a,\"b\",c\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        with_owned.interior_prefix_parser = None;
        let mut out = RecordStorage::new();
        assert!(with_owned.parse_owned_interior_prefix(b"a,\"b\",c\n", &mut out, 0).unwrap());
        assert_eq!(fields(&out), [b"a".as_slice(), b"b", b"c"]);

        let mut no_owned = Engine::from_config(b"a,\"b\",c\n", ParserSettings::unheaded(custom_dialect, Limits::DEFAULT));
        no_owned.interior_prefix_parser = None;
        assert!(
            !no_owned
                .parse_owned_interior_prefix(b"a,\"b\",c\n", &mut RecordStorage::new(), 0)
                .unwrap()
        );

        for malformed in [b"a,\"b\n".as_slice(), b"a,\"b\",c,\"d\n", b"head,\"interior\",plain,\"bad\"quote\n"] {
            let mut engine = Engine::from_config(malformed, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
            engine.interior_prefix_parser = engine.interior_handoff_parser;
            assert!(!engine.parse_owned_interior_prefix(malformed, &mut RecordStorage::new(), 0).unwrap());
        }
    }

    #[test]
    fn owned_quoted_prefix_and_interior_error_propagation() {
        // Error propagation through quoted-head, predicted-interior, and malformed-prefix paths.
        let over_fields = b"\"head\",plain,\"second\",third,fourth\n";
        let mut dyn_err = Engine::from_config(over_fields, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        dyn_err.limits = Limits::new(100, 100, 3);
        assert_eq!(
            dyn_err
                .parse_owned_record::<Dynamic>(over_fields, &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::TooManyFields { limit: 3 }
        );
        let mut csv_err = Engine::from_config(over_fields, ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        csv_err.limits = Limits::new(100, 100, 3);
        assert_eq!(
            csv_err
                .parse_owned_record::<Csv>(over_fields, &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::TooManyFields { limit: 3 }
        );

        let mut no_qprefix = Engine::from_config(b"\"bad\"quote\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        no_qprefix.quoted_prefix_parser = None;
        assert_eq!(
            no_qprefix
                .parse_owned_record::<Dynamic>(b"\"bad\"quote\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedByteAfterQuote(b'q')
        );

        let mut pred_err_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        pred_err_settings.field_count = FieldCount::Exact(3);
        let mut pred_err = Engine::from_config(b"head,\"interior\",extra,tail\n", pred_err_settings);
        pred_err.interior_quotes = 16;
        assert_eq!(
            pred_err
                .parse_owned_record::<Dynamic>(b"head,\"interior\",extra,tail\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::FieldCountMismatch { expected: 3, actual: 4 }
        );

        let mut mal_csv = Engine::from_config(
            b"\"head\",plain,\"bad\"x\n",
            ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT),
        );
        assert_eq!(
            mal_csv
                .parse_owned_record::<Csv>(b"\"head\",plain,\"bad\"x\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedByteAfterQuote(b'x')
        );

        let mut csv_fc = Engine::from_config(b"\"a\",b\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        csv_fc.field_count = FieldCount::Exact(2);
        let mut fc_out = RecordStorage::new();
        csv_fc.parse_owned_record::<Csv>(b"\"a\",b\n", &mut fc_out, 0, false).unwrap();
        assert_eq!(fields(&fc_out), [b"a".as_slice(), b"b"]);

        let mut csv_fc_bad = Engine::from_config(b"\"a\",b,c\n", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        csv_fc_bad.field_count = FieldCount::Exact(2);
        assert_eq!(
            csv_fc_bad
                .parse_owned_record::<Csv>(b"\"a\",b,c\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::FieldCountMismatch { expected: 2, actual: 3 }
        );
    }

    #[test]
    fn owned_disabled_quoting_and_delimiter_space_paths() {
        let mut noq_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        noq_settings.syntax = Syntax::Compatible(Recovery::NONE.without(Recovery::QUOTING));
        noq_settings.format_tag = FormatTag::Custom;
        let mut noq_engine = Engine::from_config(b"\"quoted\"\n", noq_settings.clone());
        let mut noq_storage = RecordStorage::new();
        noq_engine
            .parse_owned_record::<Dynamic>(b"\"quoted\"\n", &mut noq_storage, 0, false)
            .unwrap();
        assert_eq!(fields(&noq_storage), [b"\"quoted\"".as_slice()]);

        let mut general_engine = Engine::from_config(b"\"q\",unq\n", noq_settings);
        general_engine.syntax = Syntax::Compatible(Recovery::NONE.union(Recovery::QUOTING));
        let mut general_storage = RecordStorage::new();
        general_engine
            .parse_owned_record::<Dynamic>(b"\"q\",unq\n", &mut general_storage, 0, false)
            .unwrap();
        assert_eq!(fields(&general_storage), [b"q".as_slice(), b"unq"]);

        let mut noq_lim_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 10));
        noq_lim_settings.syntax = Syntax::Compatible(Recovery::NONE.without(Recovery::QUOTING));
        let mut noq_lim = Engine::from_config(b"\"abcdef\"\n", noq_lim_settings);
        assert_eq!(
            noq_lim
                .parse_owned_record::<Dynamic>(b"\"abcdef\"\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::RecordTooLarge { limit: 3 }
        );

        let mut csv_sp_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        csv_sp_settings.skip_initial_space = true;
        let mut csv_sp = Engine::from_config(b"\"quoted\",  plain\n", csv_sp_settings);
        let mut sp_out = RecordStorage::new();
        csv_sp
            .parse_owned_record::<Dynamic>(b"\"quoted\",  plain\n", &mut sp_out, 0, false)
            .unwrap();
        assert_eq!(fields(&sp_out), [b"quoted".as_slice(), b"plain"]);

        let mut sis_csv_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        sis_csv_settings.skip_initial_space = true;
        let mut sis_csv = Engine::from_config(b" a , b \n", sis_csv_settings);
        let mut sis_csv_out = RecordStorage::new();
        sis_csv
            .parse_owned_record::<Dynamic>(b" a , b \n", &mut sis_csv_out, 0, false)
            .unwrap();
        assert_eq!(fields(&sis_csv_out), [b" a ".as_slice(), b"b "]);

        let mut sis_tab_settings = ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT);
        sis_tab_settings.skip_initial_space = true;
        let mut sis_tab = Engine::from_config(b" a \t b \n", sis_tab_settings);
        let mut sis_tab_out = RecordStorage::new();
        sis_tab
            .parse_owned_record::<Dynamic>(b" a \t b \n", &mut sis_tab_out, 0, false)
            .unwrap();
        assert_eq!(fields(&sis_tab_out), [b" a ".as_slice(), b"b "]);

        let mut sp_err_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(3, 10, 10));
        sp_err_settings.syntax = Syntax::Compatible(Recovery::NONE.without(Recovery::QUOTING));
        sp_err_settings.format_tag = FormatTag::Custom;
        let mut sp_err = Engine::from_config(b"a,   b\n", sp_err_settings);
        sp_err.skip_initial_space = true;
        sp_err.location = 2;
        assert_eq!(
            sp_err
                .parse_owned_record::<Dynamic>(b"a,   b\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::RecordTooLarge { limit: 3 }
        );

        let mut sis_lim_settings = ParserSettings::unheaded(Dialect::default(), Limits::new(3, 100, 10));
        sis_lim_settings.skip_initial_space = true;
        let mut sis_lim = Engine::from_config(b"    a\n", sis_lim_settings);
        assert_eq!(
            sis_lim
                .parse_owned_record::<Dynamic>(b"    a\n", &mut RecordStorage::new(), 0, false)
                .unwrap_err()
                .kind(),
            ErrorKind::RecordTooLarge { limit: 3 }
        );
    }

    #[test]
    fn owned_plain_kernel_terminator_and_eof_record_limits() {
        for input in [b"a,b\n".as_slice(), b"a,b"] {
            let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::default(), Limits::new(2, 10, 10)));
            assert_eq!(
                engine
                    .try_parse_owned_plain::<Dynamic>(input, &mut RecordStorage::new(), 0)
                    .unwrap_err()
                    .kind(),
                ErrorKind::RecordTooLarge { limit: 2 }
            );
        }
    }
}
