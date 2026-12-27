// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared streaming state machine above [`Engine`].
//!
//! Both [`crate::stream::ByteReader`] and [`crate::stream::adapters::IoReader`]
//! drive this state machine over whatever contiguous byte slice currently holds
//! the live stream window. Keeping BOM handling, header discovery, filter
//! skipping, failure latching, and seek repositioning in one place guarantees
//! identical semantics across push and pull streaming front ends.

use core::cmp::Ordering;
use core::marker::PhantomData;

use crate::config::{BlankRecords, ParserSettings, ReadBom};
use crate::engine::{Advance, BOM, Engine, FILTER_BACKOFF};
#[cfg(any(test, feature = "std"))]
use crate::engine::{FieldAliases, TypedMapping};
use crate::format::{CsvFormat, Dynamic};
use crate::line::rebase_record;
use crate::search::{Literal, SkipSpanSummary, count1, scan_skip_span};
use crate::{ByteRecord, Error, ErrorKind, Line, Location, Predicate, TextRecord};

/// Shared streaming state above [`Engine`].
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent stream state flags kept inline on the hot path"
)]
pub(super) struct StreamCore<F = Dynamic> {
    pub(super) core: Engine,
    settings: ParserSettings,
    /// Bytes dropped from the front of the stream before the current window.
    pub(super) consumed: usize,
    /// Whether the opening BOM check has settled.
    pub(super) bom_resolved: bool,
    /// Whether the header policy discovers headers from the first input record.
    pub(super) discovers_headers: bool,
    /// Whether the configured header policy has settled.
    pub(super) headers_resolved: bool,
    /// Whether eager full-window scanning is valid for the configured options.
    pub(super) eager: bool,
    /// Stream-absolute byte offset already proved free of the current filter's
    /// literal.
    pub(super) filter_scanned_to: usize,
    /// Countdown between literal scans when matches are dense.
    pub(super) filter_backoff: u32,
    /// First fatal error latched by the stream.
    pub(super) failure: Option<Error>,
    /// Whether the latched failure has already been returned to the caller once.
    failure_reported: bool,
    /// Whether EOF has been reached.
    pub(super) done: bool,
    marker: PhantomData<fn() -> F>,
}

impl<F> core::fmt::Debug for StreamCore<F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StreamCore")
            .field("consumed", &self.consumed)
            .field("offset", &self.core.byte_offset())
            .field("bom_resolved", &self.bom_resolved)
            .field("headers_resolved", &self.headers_resolved)
            .field("done", &self.done)
            .field("failed", &self.failure.is_some())
            .finish_non_exhaustive()
    }
}

impl<F: CsvFormat> StreamCore<F> {
    /// Construct a fresh streaming core from validated parser settings.
    pub(super) fn new(settings: ParserSettings) -> Self {
        let bom_resolved = settings.bom == ReadBom::Preserve;
        let core = Engine::from_config_windowed(b"", settings.clone());
        let discovers_headers = !core.headers_settled();
        let headers_resolved = !discovers_headers;
        let eager = settings.dialect.comment.is_some() || settings.blank_records == BlankRecords::Skip;
        Self {
            core,
            settings,
            consumed: 0,
            bom_resolved,
            discovers_headers,
            headers_resolved,
            eager,
            filter_scanned_to: 0,
            filter_backoff: 0,
            failure: None,
            failure_reported: true,
            done: false,
            marker: PhantomData,
        }
    }

    /// Reset the core to the start of a fresh stream with the same settings.
    pub(super) fn reset(&mut self) {
        self.core.reset_windowed(&self.settings);
        self.consumed = 0;
        self.bom_resolved = self.settings.bom == ReadBom::Preserve;
        self.discovers_headers = !self.core.headers_settled();
        self.headers_resolved = !self.discovers_headers;
        self.filter_scanned_to = 0;
        self.filter_backoff = 0;
        self.failure = None;
        self.failure_reported = true;
        self.done = false;
    }

    /// Resolve a leading UTF-8 BOM in `window`.
    ///
    /// Returns `Ok(false)` when `window` holds only a strict prefix of the BOM
    /// and `at_eof` is false; returns `Err(RejectedBom)` immediately when
    /// [`ReadBom::Reject`] sees a BOM.
    pub(super) fn resolve_bom(&mut self, window: &[u8], at_eof: bool) -> Result<bool, Error> {
        if self.bom_resolved {
            return Ok(true);
        }
        self.resolve_bom_slow(window, at_eof)
    }

    #[cold]
    fn resolve_bom_slow(&mut self, window: &[u8], at_eof: bool) -> Result<bool, Error> {
        if window.len() < BOM.len() {
            if !at_eof && BOM.starts_with(window) {
                return Ok(false);
            }
            self.bom_resolved = true;
            return Ok(true);
        }
        self.bom_resolved = true;
        if !window.starts_with(BOM) {
            return Ok(true);
        }
        if self.settings.bom == ReadBom::Reject {
            return Err(self.fail(Error::new(ErrorKind::RejectedBom, Location::START)));
        }
        self.core.skip_detected_bom(window);
        Ok(true)
    }

    /// Settle the header record against `window`.
    ///
    /// Returns `Ok(true)` once headers are settled (or when no header discovery
    /// is needed) and `Ok(false)` when more bytes are required.
    pub(super) fn step_headers(&mut self, window: &[u8], at_eof: bool) -> Result<bool, Error> {
        self.check_failed()?;
        if !self.resolve_bom(window, at_eof)? {
            return Ok(false);
        }
        if self.headers_resolved {
            return Ok(true);
        }
        match self.core.headers_window(window, at_eof) {
            Ok(true) => {
                self.core.finish_line_fold(window);
                self.core.rebase_header_record(self.consumed);
                self.headers_resolved = true;
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(error) => {
                let consumed = self.consumed;
                Err(self.fail(rebase(error, consumed)))
            }
        }
    }

    /// Attempt to advance to the next record within `window`.
    ///
    /// When `allow_lazy` is true, eligible configurations may use the lazy or
    /// eager window scan; when false, the general window scanner is used.
    pub(super) fn step_advance(&mut self, window: &[u8], at_eof: bool, allow_lazy: bool) -> Result<Advance, Error> {
        let eager = self.eager;
        self.step_with(window, at_eof, |core| {
            if !allow_lazy {
                core.advance_window::<F>(window, at_eof)
            } else if eager {
                core.advance_window_eagerly::<F>(window, at_eof)
            } else {
                core.advance_window_lazily::<F>(window, at_eof)
            }
        })
    }

    /// Attempt to read the next byte record directly into `output`.
    pub(super) fn step_read_byte_record(&mut self, window: &[u8], at_eof: bool, output: &mut ByteRecord) -> Result<Advance, Error> {
        let outcome = self.step_with(window, at_eof, |core| core.read_window_owned::<F>(window, at_eof, output))?;
        if matches!(outcome, Advance::Record) {
            rebase_record(output, self.consumed);
        }
        Ok(outcome)
    }

    /// Attempt to read the next UTF-8 text record directly into `output`.
    pub(super) fn step_read_text_record(&mut self, window: &[u8], at_eof: bool, output: &mut TextRecord) -> Result<Advance, Error> {
        let outcome = self.step_with(window, at_eof, |core| core.read_window_text::<F>(window, at_eof, output))?;
        if matches!(outcome, Advance::Record) {
            output.rebase_location(self.consumed);
        }
        Ok(outcome)
    }

    fn step_with<Step>(&mut self, window: &[u8], at_eof: bool, step: Step) -> Result<Advance, Error>
    where
        Step: FnOnce(&mut Engine) -> Result<Advance, Error>,
    {
        self.check_failed()?;
        // #[gamma::skip(logical.and_remove_left, reason = "step_headers only checks the already-checked failure and returns Ok(true) when BOM and headers are both resolved")]
        if (!self.bom_resolved || !self.headers_resolved) && !self.step_headers(window, at_eof)? {
            return Ok(Advance::NeedMore);
        }
        match step(&mut self.core) {
            Ok(Advance::Record) => {
                self.core.finish_line_fold(window);
                Ok(Advance::Record)
            }
            Ok(Advance::NeedMore) => Ok(Advance::NeedMore),
            Ok(Advance::Done) => {
                self.done = true;
                Ok(Advance::Done)
            }
            Err(error) => {
                let consumed = self.consumed;
                Err(self.fail(rebase(error, consumed)))
            }
        }
    }

    /// Test whether the current positioned record in `window` matches
    /// `predicate` at `column`.
    pub(super) fn matches_current(&mut self, window: &[u8], predicate: &Predicate, column: usize) -> Result<bool, Error> {
        match self.core.field::<F>(window, column) {
            Ok(field) => Ok(predicate.matches_field(field)),
            Err(error) => {
                let consumed = self.consumed;
                Err(self.fail(rebase(error, consumed)))
            }
        }
    }

    /// Skip whole plain records in `window` ahead of the next occurrence of
    /// `literal`.
    pub(super) fn skip_to_candidate(&mut self, window: &[u8], literal: &Literal) {
        if !self.headers_resolved || self.failure.is_some() {
            return;
        }
        let start = self.core.byte_offset();
        let absolute = self.consumed.saturating_add(start);
        match (absolute.cmp(&self.filter_scanned_to), start.cmp(&window.len())) {
            (Ordering::Less, _) | (_, Ordering::Greater | Ordering::Equal) => return,
            (Ordering::Greater | Ordering::Equal, Ordering::Less) => {}
        }

        if self.filter_backoff > 0 {
            self.filter_backoff -= 1;
            return;
        }

        let remaining = &window[start..];
        let searched = match literal.find(remaining) {
            Some(hit) => &remaining[..hit],
            None => remaining,
        };
        self.filter_scanned_to = absolute.saturating_add(searched.len());

        let terminator = self.core.fmt_terminator::<F>();
        let Some(SkipSpanSummary::Terminators {
            count: records,
            last_offset: at,
        }) = scan_skip_span(searched, self.core.fmt_quote::<F>(), terminator)
        else {
            self.filter_backoff = FILTER_BACKOFF;
            return;
        };
        if !self.core.skipped_prefix_fits_limits(&searched[..=at]) {
            self.filter_backoff = FILTER_BACKOFF;
            return;
        }
        let through_ending = at + 1;
        self.core.skip_records::<F>(through_ending, records.get() as u64);
    }

    /// Build a [`Line`] borrowing the currently positioned record in `window`.
    pub(super) fn line<'a>(&'a mut self, window: &'a [u8]) -> Line<'a, F> {
        Line::new(&mut self.core, window, self.consumed, Some(&mut self.failure))
    }

    /// Resolve a typed column mapping once headers have settled.
    #[cfg(any(test, feature = "std"))]
    pub(super) fn resolve_optional_typed_mapping(
        &mut self,
        window: &[u8],
        names: &'static [&'static str],
        aliases: FieldAliases,
    ) -> Result<TypedMapping, Error> {
        let consumed = self.consumed;
        self.core
            .resolve_optional_typed_mapping(window, names, aliases)
            .map_err(|error| self.fail(rebase(error, consumed)))
    }
}

impl<F> StreamCore<F> {
    /// Whether the configured dialect skips comment lines.
    pub(super) const fn has_comment(&self) -> bool {
        self.settings.dialect.comment.is_some()
    }

    /// Whether the configured BOM policy preserves a leading BOM verbatim.
    #[cfg(any(test, feature = "index"))]
    pub(super) const fn preserves_bom(&self) -> bool {
        matches!(self.settings.bom, ReadBom::Preserve)
    }

    /// Return the first error that stopped the stream, if any.
    pub(super) const fn failure(&self) -> Option<&Error> {
        self.failure.as_ref()
    }

    /// Whether the stream has latched a fatal error.
    pub(super) const fn is_failed(&self) -> bool {
        self.failure.is_some()
    }

    /// Whether parsing has reached EOF or stopped after an error.
    pub(super) const fn is_done(&self) -> bool {
        self.failure.is_some() || self.core.has_failed() || self.done
    }

    /// Return the latched failure once (for drop-triggered cancellation) and
    /// [`ErrorKind::ParserFailed`] on every subsequent call.
    pub(super) fn check_failed(&mut self) -> Result<(), Error> {
        match &self.failure {
            Some(error) if !self.failure_reported => {
                self.failure_reported = true;
                Err(error.clone())
            }
            Some(error) => Err(Error::new(ErrorKind::ParserFailed, error.location())),
            None => Ok(()),
        }
    }

    /// Latch `error` as the first failure (if none is stored yet) and return it.
    pub(super) fn fail(&mut self, error: Error) -> Error {
        self.failure_reported = true;
        self.failure.get_or_insert(error).clone()
    }

    /// Cancel the stream if it has not already failed.
    pub(super) fn cancel(&mut self, window: &[u8]) {
        if self.failure.is_none() {
            let location = self.location(window);
            self.failure = Some(Error::cancelled(location));
            self.failure_reported = false;
        }
    }

    /// Cancel the stream without inspecting a caller-owned input buffer.
    pub(super) fn cancel_detached(&mut self) {
        if self.failure.is_none() {
            let mut location = self.core.folded_location();
            location.byte = location.byte.saturating_add(self.consumed);
            self.failure = Some(Error::cancelled(location));
            self.failure_reported = false;
        }
    }

    /// Whether headers are settled (or disabled).
    pub(super) fn headers_settled(&self) -> bool {
        self.headers_resolved
    }

    /// Replace the header record without consuming input.
    pub(super) fn set_headers(&mut self, headers: ByteRecord) {
        self.core.set_headers(headers);
        self.discovers_headers = false;
        self.headers_resolved = true;
    }

    /// Stream-absolute location relative to `window`.
    pub(super) fn location(&self, window: &[u8]) -> Location {
        let mut location = self.core.location(window);
        location.byte = self.consumed.saturating_add(location.byte);
        location
    }

    /// Maximum bytes of one record that a push window needs to retain before
    /// reporting a record-limit failure.
    pub(super) fn window_bound(&self) -> usize {
        self.settings
            .limits
            .max_record_bytes
            .saturating_add(2)
            .saturating_add(self.core.separator_lookahead())
    }

    /// Report the limit or syntax failure for an oversized buffered record.
    #[cold]
    pub(super) fn oversized_record_error(&mut self, buffer: &[u8]) -> Error {
        let consumed = self.consumed;
        let error = self
            .core
            .advance_window::<Dynamic>(buffer, false)
            .map_or_else(|error| rebase(error, consumed), |_| self.record_limit_error(buffer));
        self.fail(error)
    }

    /// Build a [`ErrorKind::RecordTooLarge`] report at the limit boundary.
    #[cold]
    pub(super) fn record_limit_error(&self, buffer: &[u8]) -> Error {
        let mut location = self.location(buffer);
        let requested = self.core.byte_offset();
        let (start, remaining) = match buffer.get(requested..) {
            Some(remaining) => (requested, remaining),
            None => (buffer.len(), &[][..]),
        };
        let retained = remaining.get(..=self.settings.limits.max_record_bytes).unwrap_or(remaining);
        let cut = start.saturating_add(retained.len());
        location.line = location.line.saturating_add(count1(b'\n', &buffer[start..cut]) as u64);
        location.byte = self.consumed.saturating_add(cut);
        Error::new(
            ErrorKind::RecordTooLarge {
                limit: self.settings.limits.max_record_bytes,
            },
            location,
        )
    }

    /// Rebase parser state for dropping `prefix` bytes from the front of the
    /// pre-compaction `window` and advance `consumed`.
    ///
    /// Pass the slice before compacting it, then remove `prefix` bytes from the
    /// caller-owned buffer and continue parsing with the retained suffix.
    pub(super) fn shift_window(&mut self, window: &[u8], prefix: usize) {
        self.core.shift_window(window, prefix);
        self.consumed = self.consumed.saturating_add(prefix);
    }

    /// Reset streaming position state to `location` without clearing headers or
    /// established first-record field width.
    pub(super) fn reset_stream_position(&mut self, location: Location) {
        self.consumed = location.byte;
        self.failure = None;
        self.failure_reported = true;
        self.bom_resolved = location.byte != 0 || self.settings.bom == ReadBom::Preserve;
        self.filter_scanned_to = 0;
        self.filter_backoff = 0;
        self.headers_resolved = self.core.headers_settled() && !self.core.rediscover_headers_from(location.byte);
        self.done = false;
        self.core.reset_position(location.line, location.record);
    }

    /// Prepare the stream to resume at a record boundary.
    ///
    /// Requires `location.field == 0`, resets streaming position state, and
    /// returns the byte offset from which the caller should next feed bytes.
    pub(super) fn prepare_seek(&mut self, location: Location) -> Result<usize, Error> {
        if location.field != 0 {
            return Err(Error::detailed(
                ErrorKind::Configuration,
                "CSV seek positions must identify a record boundary with field 0",
            ));
        }
        self.reset_stream_position(location);
        Ok(location.byte)
    }
}

/// Convert a window-relative error into a stream-relative one.
pub(super) fn rebase(mut error: Error, consumed: usize) -> Error {
    error.rebase_stream_window(consumed);
    error
}

#[cfg(all(test, any(test, feature = "std")))]
mod remediation_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FormatOptions, Headers, ParseOptions};

    #[test]
    fn record_limit_errors_remain_bounded_when_the_retained_view_is_shorter() {
        let settings = ParseOptions::new()
            .headers(Headers::None)
            .into_settings(FormatOptions::CSV)
            .unwrap();
        let mut stream = StreamCore::<Dynamic>::new(settings);
        let input = b"a\nb\n";
        assert!(matches!(stream.step_advance(input, true, true).unwrap(), Advance::Record));
        assert_eq!(stream.line(input).record().unwrap().get(0), Some(b"a".as_slice()));
        assert_eq!(stream.core.byte_offset(), 2);
        stream.consumed = 19;
        let error = stream.record_limit_error(&input[..1]);
        assert!(matches!(error.kind(), ErrorKind::RecordTooLarge { .. }));
        assert_eq!(error.location().byte, 20);
        assert_eq!(error.location().record, 1);
    }

    #[test]
    fn bom_resolution_never_rechecks_a_later_window() {
        for policy in [ReadBom::Detect, ReadBom::Reject] {
            for opening in [b"x".as_slice(), b"abc", b"\xef"] {
                let settings = ParseOptions::new()
                    .headers(Headers::None)
                    .into_settings(FormatOptions::CSV.read_bom(policy))
                    .expect("valid configuration");
                let mut stream = StreamCore::<Dynamic>::new(settings);
                assert!(stream.resolve_bom(opening, true).expect("opening content"));
                assert!(stream.resolve_bom(BOM, true).expect("later BOM is content"));
                assert_eq!(stream.core.byte_offset(), 0);
            }
        }
    }

    #[test]
    fn streaming_literal_pushdown_advances_whole_records_without_losing_positions() {
        let input = b"one\ntwo\nwanted\n";
        let settings = ParseOptions::new()
            .headers(Headers::None)
            .into_settings(FormatOptions::CSV)
            .expect("valid configuration");
        let mut stream = StreamCore::<Dynamic>::new(settings);
        let literal = Literal::new(b"wanted".to_vec());
        stream.skip_to_candidate(input, &literal);
        assert_eq!(stream.core.byte_offset(), 8);
        assert!(matches!(
            stream.step_advance(input, true, true).expect("matching record"),
            Advance::Record
        ));
        let mut line = stream.line(input);
        let record = line.record().expect("record");
        assert_eq!(record.get(0), Some(b"wanted".as_slice()));
        assert_eq!(record.byte_range().start, 8);
        assert_eq!(record.index(), 2);
    }

    #[test]
    fn stream_core_debug_summarizes_state_compactly() {
        let settings = ParseOptions::new()
            .headers(Headers::None)
            .into_settings(FormatOptions::CSV)
            .expect("valid configuration");
        let stream = StreamCore::<Dynamic>::new(settings);
        let formatted = format!("{stream:?}");
        assert!(formatted.contains("StreamCore"), "{formatted}");
        assert!(formatted.contains("consumed: 0"), "{formatted}");
        assert!(formatted.contains("failed: false"), "{formatted}");
    }
}
