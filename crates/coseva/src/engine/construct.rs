// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Engine construction, configuration, and reset.

#[cfg(test)]
use core::cell::Cell;
use core::mem;

#[cfg(target_arch = "x86_64")]
use coseva_unsafe::record;
use coseva_unsafe::record::PlainMaskCache;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use coseva_unsafe::search;

#[cfg(any(test, feature = "serde"))]
use super::SerdeCacheState;
#[cfg(any(test, feature = "index"))]
use super::SliceInteriorPrefixParser;
#[cfg(test)]
use super::StreamingWork;
use super::header_lookup::HeaderLookup;
use super::record_parser::{
    try_parse_default_quoted_record, try_parse_default_quoted_record_structural_windowed, try_parse_default_record,
    try_parse_default_record_windowed, try_parse_dialect_quoted_record, try_parse_dialect_record, try_parse_named_dialect_record,
};
use super::{
    Engine, NO_OFFSET, ResumeState, SliceOwnedParser, SliceQuotedPrefixParser, kernel_delimiter, needs_general_parsing, needs_record_pass,
    plain_delimiter, plain_kernel,
};
use crate::byte_record::ByteRecord;
use crate::config::{
    BlankRecords, Dialect, Escape, FieldCount, Headers, Limits, Nulls, ParserSettings, ReadBom, RecordEnding, Syntax, Whitespace,
};
#[cfg(any(test, feature = "index"))]
use crate::error::Location;
use crate::format::FormatKind;
use crate::span::SpanStorage;
#[cfg(test)]
mod remediation_tests;
#[cfg(test)]
mod survivor_tests;

#[cfg(test)]
std::thread_local! {
    static PARSER_SELECTIONS: Cell<usize> = const { Cell::new(0) };
    static OWNED_DISPATCHES: Cell<usize> = const { Cell::new(0) };
}

impl Engine {
    #[cfg(all(test, any(test, feature = "index")))]
    pub(crate) fn parser_selection_count() -> usize {
        PARSER_SELECTIONS.get()
    }

    /// Create engine state for `options`, specializing the owned-record
    /// parser for the window when the configuration allows it.
    pub(crate) fn from_config(input: &[u8], options: ParserSettings) -> Self {
        let check_field_limit = input.len() > Limits::DEFAULT.max_field_bytes;
        Self::from_config_checking(input, options, check_field_limit)
    }

    /// Create engine state positioned directly at an indexed record boundary.
    #[cfg(any(test, feature = "index"))]
    pub(crate) fn from_config_at(input: &[u8], options: ParserSettings, location: Location) -> Self {
        let check_field_limit = input.len() > Limits::DEFAULT.max_field_bytes;
        let mut engine = Self::from_config_checking(input, options, check_field_limit);
        let byte = location.byte;
        engine.location = byte;
        engine.line_base = location.line.max(1);
        engine.line_origin = byte;
        engine.folded_upto = byte;
        engine.record_index = location.record;
        engine
    }

    /// Start the default CSV parser at an indexed record boundary.
    ///
    /// Supports both LF and CRLF line endings via [`Dialect::CSV`] while
    /// skipping generic option validation and parser dispatch.
    #[cfg(any(test, feature = "index"))]
    pub(crate) fn from_default_csv_at(input: &[u8], limits: Limits, location: Location) -> Self {
        let byte = location.byte;
        let default_limits = limits == Limits::DEFAULT;
        let check_field_limit = input.len() > Limits::DEFAULT.max_field_bytes;
        let (owned_parser, quoted_parser): (Option<SliceOwnedParser>, Option<SliceInteriorPrefixParser>) = if default_limits {
            if check_field_limit {
                (
                    Some(try_parse_default_record::<true>),
                    Some(try_parse_default_quoted_record::<true>),
                )
            } else {
                (
                    Some(try_parse_default_record::<false>),
                    Some(try_parse_default_quoted_record::<false>),
                )
            }
        } else {
            (None, None)
        };
        Self {
            location: byte,
            line_base: location.line.max(1),
            line_origin: byte,
            folded_upto: byte,
            folded_lines: 0,
            record_index: location.record,
            speculative_window: false,
            dialect: Dialect::CSV,
            format_kind: FormatKind::Csv,
            limits,
            field_count: FieldCount::Flexible,
            expected_fields: None,
            consume_first_record: false,
            header_record: None,
            header_lookup: HeaderLookup::default(),
            header_lookup_ready: false,
            filter_column: None,
            typed_mapping: None,
            #[cfg(any(test, feature = "serde"))]
            serde_cache: SerdeCacheState::Uninitialized,
            headers_initialized: true,
            trim: Whitespace::NONE,
            blank_records: BlankRecords::Preserve,
            syntax: Syntax::Strict,
            skip_initial_space: false,
            nulls: Nulls::None,
            general_parsing: false,
            #[cfg(test)]
            force_general_parser: false,
            plain_kernel: true,
            batched_plain: true,
            batched_plain_unchecked: default_limits,
            general_plain_fast: true,
            positioned_owned_fast: default_limits,
            #[cfg(target_arch = "x86_64")]
            owned_quoted_clmul: record::owned_quoted_clmul_token(),
            borrowed_fast_nulls: false,
            windowed: false,
            plain_mask_cache: PlainMaskCache::default(),
            kernel_delimiter: None,
            plain_delimiter: Some(b','),
            record_pass: false,
            interior_quotes: 0,
            borrowed_quotes: 0,
            ascii_structural_backoff: 0,
            ascii_structural_succeeded: false,
            skips_records: false,
            spans: SpanStorage::with_capacity(0),
            staged_record: None,
            staged_valid: false,
            staged_form_owned: false,
            owned_parser,
            quoted_prefix_parser: quoted_parser,
            interior_prefix_parser: None,
            interior_handoff_parser: quoted_parser,
            multi_quote_parser: quoted_parser,
            filter_backoff: 0,
            owned_hint: (0, 0),
            cursor_start: NO_OFFSET,
            cursor_index: 0,
            cursor_end: NO_OFFSET,
            resume: ResumeState::new(),
            #[cfg(test)]
            streaming_work: StreamingWork::default(),
            failed: false,
            terminated: false,
        }
    }

    /// Build a parser over a growing window, so field limits always apply.
    ///
    /// A slice knows its final width up front; a widening window does not.
    pub(crate) fn from_config_windowed(input: &[u8], options: ParserSettings) -> Self {
        let mut engine = Self::from_config_checking(input, options, true);
        engine.windowed = true;
        // #[gamma::skip(stmt.delete_call, reason = "the existing parsers already check field limits; windowed wrappers only omit impossible checks for small buffers")]
        engine.use_windowed_default_parsers();
        engine
    }

    /// Give the default dialect the parsers that check field limits once the
    /// window is wide enough to hold an oversized field.
    // #[gamma::skip(fn_value.unit, reason = "the existing CSV parsers already check field limits; these wrappers only avoid impossible checks when the complete buffer fits the limit")]
    fn use_windowed_default_parsers(&mut self) {
        // #[gamma::skip(cond.always_false, reason = "declining this optimization leaves the equivalent checked CSV parsers selected by from_config_checking or reset_from_config")]
        if self.dialect == Dialect::CSV && self.owned_parser.is_some() {
            // #[gamma::skip(stmt.delete_assign, reason = "the existing checked CSV parser is equivalent to the wrapper, which only skips impossible field-limit checks")]
            self.owned_parser = Some(try_parse_default_record_windowed);
            // #[gamma::skip(stmt.delete_assign, reason = "the existing checked quoted CSV parser differs only in redundant field-limit checks for small buffers")]
            self.quoted_prefix_parser = Some(try_parse_default_quoted_record_structural_windowed);
            // #[gamma::skip(stmt.delete_assign, reason = "the existing checked quoted CSV handoff differs only in redundant field-limit checks for small buffers")]
            self.interior_handoff_parser = Some(try_parse_default_quoted_record_structural_windowed);
            // #[gamma::skip(stmt.delete_assign, reason = "the existing checked multi-quote CSV parser differs only in redundant field-limit checks for small buffers")]
            self.multi_quote_parser = Some(try_parse_default_quoted_record_structural_windowed);
        }
    }

    /// Select every specialized parser a configuration allows.
    fn select_parsers(&mut self, options: &ParserSettings, check_field_limit: bool) {
        #[cfg(test)]
        PARSER_SELECTIONS.set(PARSER_SELECTIONS.get() + 1);
        if options.dialect == Dialect::CSV
            && options.limits == Limits::DEFAULT
            && options.field_count == FieldCount::Flexible
            && options.trim == Whitespace::NONE
            && options.blank_records == BlankRecords::Preserve
            && options.syntax == Syntax::Strict
            && !options.skip_initial_space
            && options.nulls == Nulls::None
        {
            self.batched_plain = true;
            self.batched_plain_unchecked = true;
            self.general_plain_fast = plain_kernel(options);
            self.positioned_owned_fast = true;
            self.borrowed_fast_nulls = false;
            if check_field_limit {
                self.owned_parser = Some(try_parse_default_record::<true>);
                self.quoted_prefix_parser = Some(try_parse_default_quoted_record::<true>);
                self.multi_quote_parser = Some(try_parse_default_quoted_record::<true>);
            } else {
                self.owned_parser = Some(try_parse_default_record::<false>);
                self.quoted_prefix_parser = Some(try_parse_default_quoted_record::<false>);
                self.multi_quote_parser = Some(try_parse_default_quoted_record::<false>);
            }
            self.interior_prefix_parser = None;
            self.interior_handoff_parser = self.multi_quote_parser;
            return;
        }
        self.batched_plain = !options.skip_initial_space;
        self.batched_plain_unchecked = options.dialect.escape.unquoted_byte().is_none() && options.limits == Limits::DEFAULT;
        self.general_plain_fast = plain_kernel(options)
            && options.dialect.comment.is_none()
            && options.blank_records != BlankRecords::Skip
            && matches!(options.dialect.delimiter, b',' | b'\t' | b';' | b'|');
        let base_eligible = options.limits == Limits::DEFAULT
            && options.field_count == FieldCount::Flexible
            && options.trim == Whitespace::NONE
            && options.blank_records == BlankRecords::Preserve
            && options.syntax == Syntax::Strict
            && !options.skip_initial_space;
        self.positioned_owned_fast = options.limits == Limits::DEFAULT
            && options.field_count == FieldCount::Flexible
            && options.trim == Whitespace::NONE
            && options.syntax == Syntax::Strict
            && !options.skip_initial_space
            && options.nulls == Nulls::None
            && options.dialect.quote == b'"'
            && options.dialect.escape == Escape::DoubleQuote
            && options.dialect.record_ending == RecordEnding::Newline
            && !options.dialect.multibyte()
            && matches!(options.dialect.delimiter, b',' | b'\t' | b';' | b'|');
        self.borrowed_fast_nulls = base_eligible
            && options.nulls == Nulls::PostgresCsv
            && matches!(options.dialect, Dialect::CSV | Dialect::TSV | Dialect::SEMICOLON | Dialect::PIPE);
        self.owned_parser = Self::owned_parser_for(options, check_field_limit);
        let owned = self.owned_parser.is_some();
        let quoted_parser = Self::quoted_prefix_parser_for(options, owned, check_field_limit);
        self.quoted_prefix_parser = quoted_parser;
        self.interior_prefix_parser = None;
        self.multi_quote_parser = quoted_parser;
        self.interior_handoff_parser = quoted_parser;
    }

    /// Select the specialized whole-record parser a configuration allows.
    fn owned_parser_for(options: &ParserSettings, check_field_limit: bool) -> Option<SliceOwnedParser> {
        #[cfg(test)]
        OWNED_DISPATCHES.set(OWNED_DISPATCHES.get() + 1);
        let eligible = options.limits == Limits::DEFAULT
            && options.field_count == FieldCount::Flexible
            && options.trim == Whitespace::NONE
            && options.blank_records == BlankRecords::Preserve
            && options.syntax == Syntax::Strict
            && !options.skip_initial_space
            && options.nulls == Nulls::None;
        let owned_parser: Option<SliceOwnedParser> = if !eligible {
            None
        } else if options.dialect == Dialect::CSV {
            Some(if check_field_limit {
                try_parse_default_record::<true>
            } else {
                try_parse_default_record::<false>
            })
        } else {
            match options.dialect {
                Dialect::TSV => Some(if check_field_limit {
                    try_parse_dialect_record::<b'\t', true>
                } else {
                    try_parse_dialect_record::<b'\t', false>
                }),
                Dialect::SEMICOLON => Some(if check_field_limit {
                    try_parse_dialect_record::<b';', true>
                } else {
                    try_parse_dialect_record::<b';', false>
                }),
                Dialect::PIPE => Some(if check_field_limit {
                    try_parse_dialect_record::<b'|', true>
                } else {
                    try_parse_dialect_record::<b'|', false>
                }),
                Dialect::BACKSLASH_CSV => Some(if check_field_limit {
                    try_parse_named_dialect_record::<b',', true>
                } else {
                    try_parse_named_dialect_record::<b',', false>
                }),
                Dialect::BACKSLASH_TSV => Some(if check_field_limit {
                    try_parse_named_dialect_record::<b'\t', true>
                } else {
                    try_parse_named_dialect_record::<b'\t', false>
                }),
                _ => None,
            }
        };
        owned_parser
    }

    /// Select the shared quote-aware prefix parser for supported doubled-quote
    /// dialects.
    ///
    /// An eligible whole-record parser (`owned_parser == true`) is necessary,
    /// and prefix parsing is limited to the supported doubled-quote dialects
    /// (`CSV`, `TSV`, `SEMICOLON`, `PIPE`), excluding the named backslash
    /// dialects (`BACKSLASH_CSV`, `BACKSLASH_TSV`).
    fn quoted_prefix_parser_for(options: &ParserSettings, owned_parser: bool, check_field_limit: bool) -> Option<SliceQuotedPrefixParser> {
        // gamma::skip(cond.always_false, reason = "mutation causes non-termination or unbounded resource use")
        // gamma::skip(cond.negate, reason = "mutation causes non-termination or unbounded resource use")
        if !owned_parser {
            return None;
        }
        Some(match (options.dialect, check_field_limit) {
            (Dialect::CSV, true) => try_parse_default_quoted_record::<true>,
            (Dialect::CSV, false) => try_parse_default_quoted_record::<false>,
            (Dialect::TSV, true) => try_parse_dialect_quoted_record::<b'\t', true>,
            (Dialect::TSV, false) => try_parse_dialect_quoted_record::<b'\t', false>,
            (Dialect::SEMICOLON, true) => try_parse_dialect_quoted_record::<b';', true>,
            (Dialect::SEMICOLON, false) => try_parse_dialect_quoted_record::<b';', false>,
            (Dialect::PIPE, true) => try_parse_dialect_quoted_record::<b'|', true>,
            (Dialect::PIPE, false) => try_parse_dialect_quoted_record::<b'|', false>,
            _ => return None,
        })
    }

    fn from_config_checking(input: &[u8], mut options: ParserSettings, check_field_limit: bool) -> Self {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let _ = search::x86_features();
        let general_parsing = needs_general_parsing(options.dialect, options.trim);
        let format_kind = FormatKind::of(&options);
        let location = usize::from(options.bom == ReadBom::Detect && input.starts_with(b"\xEF\xBB\xBF")) * 3;
        let headers = mem::replace(&mut options.headers, Headers::None);
        let (consume_first_record, header_record, headers_initialized) = match headers {
            Headers::None => (false, None, true),
            Headers::FirstRecord => (true, None, false),
            Headers::Provided(record) => (false, Some(record), true),
        };
        let expected_fields = header_record
            .as_ref()
            .filter(|_| options.field_count == FieldCount::MatchFirst)
            .map(ByteRecord::len);
        let mut reader = Self {
            location,
            line_base: 1,
            line_origin: 0,
            folded_upto: 0,
            folded_lines: 0,
            record_index: 0,
            speculative_window: false,
            dialect: options.dialect,
            format_kind,
            limits: options.limits,
            field_count: options.field_count,
            expected_fields,
            consume_first_record,
            header_record,
            header_lookup: HeaderLookup::default(),
            header_lookup_ready: false,
            filter_column: None,
            typed_mapping: None,
            #[cfg(any(test, feature = "serde"))]
            serde_cache: SerdeCacheState::Uninitialized,
            headers_initialized,
            trim: options.trim,
            blank_records: options.blank_records,
            syntax: options.syntax,
            skip_initial_space: options.skip_initial_space,
            nulls: options.nulls,
            general_parsing,
            #[cfg(test)]
            force_general_parser: options.force_general_parser,
            plain_kernel: plain_kernel(&options),
            batched_plain:
            // #[gamma::skip(literal.bool_flip, reason = "select_parsers overwrites this flag on every path before the constructed engine escapes")]
            false,
            batched_plain_unchecked:
            // #[gamma::skip(literal.bool_flip, reason = "select_parsers overwrites this flag on every path before the constructed engine escapes")]
            false,
            general_plain_fast:
            // #[gamma::skip(literal.bool_flip, reason = "select_parsers overwrites this flag on every path before the constructed engine escapes")]
            false,
            positioned_owned_fast:
            // #[gamma::skip(literal.bool_flip, reason = "select_parsers overwrites this flag on every path before the constructed engine escapes")]
            false,
            #[cfg(target_arch = "x86_64")]
            owned_quoted_clmul: if options.dialect.escape == Escape::DoubleQuote {
                record::owned_quoted_clmul_token()
            } else {
                None
            },
            borrowed_fast_nulls:
            // #[gamma::skip(literal.bool_flip, reason = "select_parsers overwrites this flag on every path before the constructed engine escapes")]
            false,
            windowed: false,
            plain_mask_cache: Self::configured_plain_mask_cache(&options),
            kernel_delimiter: kernel_delimiter(options.dialect),
            plain_delimiter: plain_delimiter(options.dialect),
            record_pass: needs_record_pass(options.dialect, options.nulls),
            interior_quotes: 0,
            borrowed_quotes: 0,
            ascii_structural_backoff: 0,
            ascii_structural_succeeded: false,
            skips_records: options.dialect.comment.is_some()
                || options.blank_records == BlankRecords::Skip,
            // Allocate span storage lazily on first borrowed parse so
            // construction and owned-record parsers never pay an upfront
            // heap allocation.
            spans: SpanStorage::with_capacity(0),
            staged_record: None,
            staged_valid: false,
            staged_form_owned: false,
            owned_parser: None,
            quoted_prefix_parser: None,
            interior_prefix_parser: None,
            interior_handoff_parser: None,
            multi_quote_parser: None,
            filter_backoff: 0,
            owned_hint: (0, 0),
            cursor_start: NO_OFFSET,
            cursor_index: 0,
            cursor_end: NO_OFFSET,
            resume: ResumeState::new(),
            #[cfg(test)]
            streaming_work: StreamingWork::default(),
            failed: false,
            terminated: false,
        };
        reader.select_parsers(&options, check_field_limit);
        reader
    }

    #[cfg(target_arch = "x86_64")]
    fn configured_plain_mask_cache(options: &ParserSettings) -> PlainMaskCache {
        PlainMaskCache::with_certification(Self::plain_mask_certification(options))
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn configured_plain_mask_cache(_: &ParserSettings) -> PlainMaskCache {
        PlainMaskCache::default()
    }

    #[cfg(target_arch = "x86_64")]
    const fn plain_mask_certification(options: &ParserSettings) -> coseva_unsafe::record::PlainMaskCertification {
        use coseva_unsafe::record::PlainMaskCertification;
        if let Some(escape) = options.dialect.escape.unquoted_byte() {
            PlainMaskCertification::AbsentByte(escape)
        } else if matches!(options.nulls, Nulls::Mysql) {
            PlainMaskCertification::AbsentByte(b'\\')
        } else if matches!(options.dialect.record_ending, RecordEnding::CrLf) {
            PlainMaskCertification::StrictCrLf
        } else if matches!(options.nulls, Nulls::PostgresCsv) {
            PlainMaskCertification::NoEmptyFields
        } else {
            PlainMaskCertification::None
        }
    }

    /// Reset runtime state to the start of a fresh growing window under the
    /// same `options`, retaining grown span and cache allocations.
    pub(crate) fn reset_windowed(&mut self, options: &ParserSettings) {
        self.plain_mask_cache = Self::configured_plain_mask_cache(options);

        let (consume_first_record, header_record, headers_initialized) = match &options.headers {
            Headers::None => (false, None, true),
            Headers::FirstRecord => (true, None, false),
            Headers::Provided(record) => (false, Some(record.clone()), true),
        };
        self.expected_fields = if options.field_count == FieldCount::MatchFirst {
            header_record.as_ref().map(ByteRecord::len)
        } else {
            None
        };
        self.consume_first_record = consume_first_record;
        self.header_record = header_record;
        self.headers_initialized = headers_initialized;

        self.reset_position(1, u64::MIN);
        self.speculative_window = false;
        self.interior_prefix_parser = None;
        self.interior_quotes -= self.interior_quotes;
        self.borrowed_quotes -= self.borrowed_quotes;
        self.ascii_structural_backoff -= self.ascii_structural_backoff;
        self.ascii_structural_succeeded = false;
        self.owned_hint = (0, 0);
        self.staged_form_owned = false;
        #[cfg(test)]
        {
            self.streaming_work = StreamingWork::default();
        }
        self.spans.clear();
        #[cfg(any(test, feature = "serde"))]
        self.serde_cache.reset();

        // Drops every header-derived lookup and marks the Serde cache for a
        // resync on its next use.
        self.on_headers_changed();
    }

    /// Reset an existing engine for a new configuration over an empty windowed
    /// buffer.
    ///
    /// Observable state and the selected parsers match a fresh
    /// [`Self::from_config_windowed`] engine; grown parse and cache
    /// allocations are retained.
    #[cfg(test)]
    pub(super) fn reset_for(&mut self, options: &ParserSettings) {
        self.select_parsers(options, true);
        self.dialect = options.dialect;
        self.limits = options.limits;
        self.field_count = options.field_count;
        self.trim = options.trim;
        self.blank_records = options.blank_records;
        self.syntax = options.syntax;
        self.skip_initial_space = options.skip_initial_space;
        self.nulls = options.nulls;
        self.general_parsing = needs_general_parsing(options.dialect, options.trim);
        #[cfg(test)]
        {
            self.force_general_parser = options.force_general_parser;
        }
        // Deliberately not `!self.general_parsing`: see `needs_general_parsing`.
        self.format_kind = FormatKind::of(options);
        self.plain_kernel = plain_kernel(options);
        #[cfg(target_arch = "x86_64")]
        {
            self.owned_quoted_clmul = if options.dialect.escape == Escape::DoubleQuote {
                record::owned_quoted_clmul_token()
            } else {
                None
            };
        }
        self.kernel_delimiter = kernel_delimiter(options.dialect);
        self.plain_delimiter = plain_delimiter(options.dialect);
        self.record_pass = needs_record_pass(options.dialect, options.nulls);
        self.windowed = true;
        self.use_windowed_default_parsers();
        self.skips_records = options.dialect.comment.is_some() || options.blank_records == BlankRecords::Skip;
        self.reset_windowed(options);
    }
}

#[cfg(test)]
mod tests {
    use core::iter;

    use super::*;
    use crate::config::Recovery;
    use crate::error::ErrorKind;
    use crate::format::Dynamic;

    fn parser_accepts(parser: SliceOwnedParser, input: &[u8]) -> bool {
        let mut output = ByteRecord::new();
        parser(input, &mut output.storage).is_some()
    }

    fn prefix_accepts(parser: SliceInteriorPrefixParser, input: &[u8]) -> bool {
        let mut output = ByteRecord::new();
        parser(input, &mut output.storage).is_some()
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn specialized_parsers_match_every_named_dialect_and_limit_mode() {
        let cases = [
            (Dialect::CSV, &b"a,b\n"[..]),
            (Dialect::TSV, &b"a\tb\n"[..]),
            (Dialect::SEMICOLON, &b"a;b\n"[..]),
            (Dialect::PIPE, &b"a|b\n"[..]),
            (Dialect::BACKSLASH_CSV, &b"\"a\\\"b\",c\n"[..]),
            (Dialect::BACKSLASH_TSV, &b"\"a\\\"b\"\tc\n"[..]),
        ];
        let mut oversized = vec![b'a'; Limits::DEFAULT.max_field_bytes + 1];
        oversized.push(b'\n');

        for (dialect, sample) in cases {
            let settings = ParserSettings::unheaded(dialect, Limits::DEFAULT);
            let selected = Engine::owned_parser_for(&settings, false).expect("every named dialect has an owned parser");
            assert!(parser_accepts(selected, sample));
            assert!(parser_accepts(selected, &oversized));

            let selected = Engine::owned_parser_for(&settings, true).expect("every named dialect has a field-checking parser");
            assert!(parser_accepts(selected, sample));
            assert!(!parser_accepts(selected, &oversized));
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn parser_selection_observes_eligibility_and_input_length_boundaries() {
        let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        let exact = vec![b'a'; Limits::DEFAULT.max_field_bytes];
        let engine = Engine::from_config(&exact, settings.clone());
        let mut oversized = vec![b'a'; Limits::DEFAULT.max_field_bytes + 1];
        oversized.push(b'\n');
        assert!(parser_accepts(
            engine.owned_parser.expect("exact-bound input stays unchecked"),
            &oversized,
        ));

        let over = vec![b'a'; Limits::DEFAULT.max_field_bytes + 1];
        let engine = Engine::from_config(&over, settings.clone());
        assert!(!parser_accepts(
            engine.owned_parser.expect("over-bound input checks fields"),
            &oversized,
        ));

        let mut ineligible = settings.clone();
        let mut variants = Vec::new();
        ineligible.limits = Limits::new(32, 16, 4);
        variants.push(ineligible.clone());
        ineligible = settings.clone();
        ineligible.field_count = FieldCount::Exact(2);
        variants.push(ineligible.clone());
        ineligible = settings.clone();
        ineligible.trim = Whitespace::FIELDS;
        variants.push(ineligible.clone());
        ineligible = settings.clone();
        ineligible.blank_records = BlankRecords::Skip;
        variants.push(ineligible.clone());
        ineligible = settings.clone();
        ineligible.syntax = Syntax::Compatible(Recovery::PERMISSIVE);
        variants.push(ineligible.clone());
        ineligible = settings.clone();
        ineligible.skip_initial_space = true;
        variants.push(ineligible.clone());
        ineligible = settings;
        ineligible.nulls = Nulls::Mysql;
        variants.push(ineligible);

        for variant in variants {
            assert!(Engine::owned_parser_for(&variant, false).is_none());
            assert!(Engine::quoted_prefix_parser_for(&variant, true, false).is_some());
            assert!(Engine::quoted_prefix_parser_for(&variant, false, false).is_none());
        }

        let tsv = ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT);
        assert!(Engine::quoted_prefix_parser_for(&tsv, true, false).is_some());

        let backslash = ParserSettings::unheaded(Dialect::BACKSLASH_TSV, Limits::DEFAULT);
        assert!(Engine::quoted_prefix_parser_for(&backslash, true, false).is_none());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn windowed_default_parsers_check_fields_only_when_the_window_can_exceed_the_limit() {
        let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        let engine = Engine::from_config_windowed(b"", settings);
        let owned = engine.owned_parser.expect("windowed owned parser");
        let quoted = engine.quoted_prefix_parser.expect("windowed quoted-prefix parser");
        assert!(engine.interior_prefix_parser.is_none());
        let structural = engine.multi_quote_parser.expect("windowed structural parser");

        assert!(parser_accepts(owned, b"a,b\n"));
        assert!(prefix_accepts(quoted, b"\"a\",b\n"));
        assert!(prefix_accepts(structural, b"a,\"b\",c\n"));
        assert!(prefix_accepts(structural, b"\"a\",\"b\"\n"));

        let mut oversized = vec![b'a'; Limits::DEFAULT.max_field_bytes + 1];
        oversized.push(b'\n');
        assert!(!parser_accepts(owned, &oversized));

        let mut quoted_oversized = Vec::with_capacity(oversized.len() + 2);
        quoted_oversized.push(b'"');
        quoted_oversized.extend_from_slice(&oversized[..oversized.len() - 1]);
        quoted_oversized.extend_from_slice(b"\"\n");
        assert!(!prefix_accepts(quoted, &quoted_oversized));

        let mut interior_oversized = b"x,".to_vec();
        interior_oversized.extend_from_slice(&quoted_oversized);
        assert!(!prefix_accepts(structural, &interior_oversized));
        assert!(!prefix_accepts(structural, &quoted_oversized));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native tests check production-sized default limits; compact parser and streaming-limit tests are the manual Miri targets"
    )]
    fn csv_prefix_parsers_match_limit_mode_and_parser_presence() {
        let settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        let quoted_unchecked = Engine::quoted_prefix_parser_for(&settings, true, false).expect("CSV has a quoted-prefix parser");
        let quoted_checked = Engine::quoted_prefix_parser_for(&settings, true, true).expect("CSV has a checked quoted-prefix parser");
        let mut quoted_oversized = Vec::with_capacity(Limits::DEFAULT.max_field_bytes + 5);
        quoted_oversized.push(b'"');
        quoted_oversized.extend(iter::repeat_n(b'a', Limits::DEFAULT.max_field_bytes + 1));
        quoted_oversized.extend_from_slice(b"\"\n");
        assert!(prefix_accepts(quoted_unchecked, &quoted_oversized));
        assert!(!prefix_accepts(quoted_checked, &quoted_oversized));

        assert!(Engine::quoted_prefix_parser_for(&settings, false, false).is_none());

        let unchecked_engine = Engine::from_config(b"\"a\"\n", settings.clone());
        let checked_engine = Engine::from_config_checking(b"\"a\"\n", settings, true);
        for parser in [
            unchecked_engine.quoted_prefix_parser,
            unchecked_engine.interior_handoff_parser,
            unchecked_engine.multi_quote_parser,
        ] {
            assert!(prefix_accepts(parser.expect("unchecked CSV prefix parser"), &quoted_oversized));
        }
        for parser in [
            checked_engine.quoted_prefix_parser,
            checked_engine.interior_handoff_parser,
            checked_engine.multi_quote_parser,
        ] {
            assert!(!prefix_accepts(parser.expect("checked CSV prefix parser"), &quoted_oversized));
        }
    }

    #[test]
    fn construction_applies_bom_provided_headers_and_match_first_width() {
        let mut provided = ByteRecord::new();
        provided.push_field(b"left");
        provided.push_field(b"right");

        let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        settings.headers = Headers::Provided(provided.clone());
        settings.field_count = FieldCount::MatchFirst;
        let input = b"\xEF\xBB\xBFa,b\nc,d,e\n";
        let mut engine = Engine::from_config(input, settings);

        assert_eq!(engine.header_record(), Some(&provided));
        assert_eq!(engine.location(input).byte, 3);
        assert_eq!(engine.location(input).line, 1);

        assert!(engine.advance::<Dynamic>(input).expect("matching row advances"));
        let record = engine.record::<Dynamic>(input).expect("matching row parses");
        assert_eq!(record.iter().collect::<Vec<_>>(), [b"a", b"b"]);

        assert!(engine.advance::<Dynamic>(input).expect("wider row frames before field count check"));
        let error = engine
            .record::<Dynamic>(input)
            .expect_err("row wider than provided headers fails MatchFirst");
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 3 });
    }

    #[test]
    fn construction_applies_each_header_and_skip_policy() {
        let mut provided = ByteRecord::new();
        provided.push_field(b"x");
        provided.push_field(b"y");

        for (headers, consume, initialized, width) in [
            (Headers::None, false, true, None),
            (Headers::FirstRecord, true, false, None),
            (Headers::Provided(provided.clone()), false, true, Some(2)),
        ] {
            let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
            settings.headers = headers;
            settings.field_count = FieldCount::MatchFirst;
            let engine = Engine::from_config(b"a,b\n", settings);
            assert_eq!(engine.consume_first_record, consume);
            assert_eq!(engine.headers_initialized, initialized);
            assert_eq!(engine.expected_fields, width);
        }

        let mut flexible = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        flexible.headers = Headers::Provided(provided);
        let engine = Engine::from_config(b"a,b\n", flexible);
        assert_eq!(engine.expected_fields, None);

        let mut skipping = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        skipping.dialect.comment = Some(b'#');
        assert!(Engine::from_config(b"", skipping.clone()).skips_records);
        skipping.dialect.comment = None;
        skipping.blank_records = BlankRecords::Skip;
        assert!(Engine::from_config(b"", skipping).skips_records);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the test dirties and then checks every piece of observable engine state"
    )]
    fn reset_replaces_configuration_and_clears_all_observable_state() {
        let input = b"old,value\n";
        let mut engine = Engine::from_config(input, ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        assert!(engine.advance::<Dynamic>(input).expect("old record positions"));
        let _ = engine.record::<Dynamic>(input).expect("old record parses");
        engine.store_filter_column(b"old", 7);
        engine.header_lookup_ready = true;
        engine.location = 8;
        engine.line_base = 9;
        engine.line_origin = 7;
        engine.folded_upto = 6;
        engine.folded_lines = 5;
        engine.record_index = 4;
        engine.interior_quotes = 3;
        engine.filter_backoff = 2;
        engine.cursor_start = 1;
        engine.cursor_index = 2;
        engine.cursor_end = 3;
        engine.resume = ResumeState::ignored(1, 3);
        engine.failed = true;
        engine.terminated = true;
        engine.staged_valid = true;
        #[cfg(any(test, feature = "serde"))]
        {
            let mut cached_headers = ByteRecord::new();
            cached_headers.push_field(b"cached");
            engine.serde_cache.sync(Some(&cached_headers));
            let mut row = ByteRecord::new();
            row.push_field(b"1");
            let decoded: alloc::collections::BTreeMap<String, String> =
                crate::serde::deserialize_byte_record(&row, engine.serde_cache.ready()).unwrap();
            assert_eq!(decoded.get("cached").map(String::as_str), Some("1"));
        }

        let mut headers = ByteRecord::new();
        headers.push_field(b"a");
        headers.push_field(b"b");
        let mut settings = ParserSettings::unheaded(Dialect::PYTHON_ESCAPED, Limits::new(91, 17, 3));
        settings.dialect.comment = Some(b'#');
        settings.headers = Headers::Provided(headers.clone());
        settings.field_count = FieldCount::MatchFirst;
        settings.trim = Whitespace::FIELDS.unquoted_only();
        settings.blank_records = BlankRecords::Skip;
        settings.syntax = Syntax::Compatible(Recovery::PERMISSIVE);
        settings.skip_initial_space = true;
        settings.nulls = Nulls::Mysql;

        engine.reset_for(&settings);

        assert_eq!(engine.location, 0);
        assert_eq!(engine.line_base, 1);
        assert_eq!(engine.line_origin, 0);
        assert_eq!(engine.folded_upto, 0);
        assert_eq!(engine.folded_lines, 0);
        assert_eq!(engine.record_index, 0);
        assert_eq!(engine.dialect, settings.dialect);
        assert_eq!(engine.format_kind, FormatKind::of(&settings));
        assert_eq!(engine.limits, settings.limits);
        assert_eq!(engine.field_count, FieldCount::MatchFirst);
        assert_eq!(engine.expected_fields, Some(2));
        assert!(!engine.consume_first_record);
        assert_eq!(engine.header_record, Some(headers));
        assert!(engine.headers_initialized);
        assert_eq!(engine.trim, settings.trim);
        assert_eq!(engine.blank_records, BlankRecords::Skip);
        assert_eq!(engine.syntax, settings.syntax);
        assert!(engine.skip_initial_space);
        assert_eq!(engine.nulls, Nulls::Mysql);
        assert!(engine.general_parsing);
        assert!(!engine.plain_kernel);
        assert!(engine.record_pass);
        assert!(engine.skips_records);
        assert_eq!(engine.spans.len(), 0);
        assert!(!engine.header_lookup_ready);
        assert!(engine.filter_column.is_none());
        assert_eq!(engine.interior_quotes, 0);
        assert_eq!(engine.filter_backoff, 0);
        assert_eq!(engine.cursor_start, NO_OFFSET);
        assert_eq!(engine.cursor_index, 0);
        assert_eq!(engine.cursor_end, NO_OFFSET);
        assert_eq!(engine.resume.record_start, NO_OFFSET);
        assert!(engine.windowed);
        assert!(!engine.failed);
        assert!(!engine.terminated);
        assert!(engine.owned_parser.is_none());
        assert!(engine.quoted_prefix_parser.is_none());
        assert!(engine.interior_prefix_parser.is_none());
        assert!(engine.interior_handoff_parser.is_none());
        assert!(engine.multi_quote_parser.is_none());
        #[cfg(any(test, feature = "serde"))]
        {
            assert!(!engine.serde_cache.is_ready());
            assert!(matches!(engine.serde_cache, SerdeCacheState::Stale(_)));
            if let SerdeCacheState::Stale(ref stale_cache) = engine.serde_cache {
                let mut row = ByteRecord::new();
                row.push_field(b"1");
                let error = crate::serde::deserialize_byte_record::<alloc::collections::BTreeMap<String, String>>(&row, Some(stale_cache))
                    .unwrap_err();
                assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 0, actual: 1 });
            }
        }

        let mut blank_only = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        blank_only.blank_records = BlankRecords::Skip;
        engine.reset_for(&blank_only);
        assert!(engine.skips_records);

        let mut comment_only = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        comment_only.dialect.comment = Some(b'#');
        engine.reset_for(&comment_only);
        assert!(engine.skips_records);

        let new_input = b"new,value\n";
        assert!(engine.advance::<Dynamic>(new_input).expect("reset engine positions a new record"));
        let record = engine.record::<Dynamic>(new_input).expect("reset engine parses with a fresh cache");
        assert_eq!(record.get(0), Some(&b"new"[..]));
        assert_eq!(record.get(1), Some(&b"value"[..]));

        let eligible = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        engine.reset_for(&eligible);
        assert!(engine.plain_kernel);
        assert!(engine.owned_parser.is_some());
        assert!(engine.quoted_prefix_parser.is_some());
        assert!(engine.interior_prefix_parser.is_none());
        assert!(engine.interior_handoff_parser.is_some());
        assert!(engine.multi_quote_parser.is_some());
        // Native tests retain production-sized limits. Miri checks the restored state above.
        #[cfg(not(miri))]
        {
            let mut oversized = vec![b'a'; Limits::DEFAULT.max_field_bytes + 1];
            oversized.push(b'\n');
            assert!(!parser_accepts(
                engine.owned_parser.expect("reset restores the owned parser"),
                &oversized,
            ));

            let mut quoted_oversized = Vec::with_capacity(Limits::DEFAULT.max_field_bytes + 5);
            quoted_oversized.push(b'"');
            quoted_oversized.extend(iter::repeat_n(b'a', Limits::DEFAULT.max_field_bytes + 1));
            quoted_oversized.extend_from_slice(b"\"\n");
            assert!(!prefix_accepts(
                engine.quoted_prefix_parser.expect("reset restores the quoted-prefix parser"),
                &quoted_oversized,
            ));
            assert!(!prefix_accepts(
                engine.multi_quote_parser.expect("reset restores the multi-quote parser"),
                &quoted_oversized,
            ));
        }
    }

    #[test]
    fn reset_applies_each_header_policy_and_first_record_width_rule() {
        let mut engine = Engine::from_config(b"", ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT));
        let mut provided = ByteRecord::new();
        provided.push_field(b"x");
        provided.push_field(b"y");
        provided.push_field(b"z");

        for (headers, consume, initialized, width) in [
            (Headers::None, false, true, None),
            (Headers::FirstRecord, true, false, None),
            (Headers::Provided(provided.clone()), false, true, Some(3)),
        ] {
            let mut settings = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
            settings.headers = headers;
            settings.field_count = FieldCount::MatchFirst;
            engine.consume_first_record = !consume;
            engine.headers_initialized = !initialized;
            engine.expected_fields = Some(99);
            engine.reset_for(&settings);
            assert_eq!(engine.consume_first_record, consume);
            assert_eq!(engine.headers_initialized, initialized);
            assert_eq!(engine.expected_fields, width);
        }

        let mut flexible = ParserSettings::unheaded(Dialect::CSV, Limits::DEFAULT);
        flexible.headers = Headers::Provided(provided);
        flexible.field_count = FieldCount::Flexible;
        engine.expected_fields = Some(99);
        engine.reset_for(&flexible);
        assert_eq!(engine.expected_fields, None);
    }
}
