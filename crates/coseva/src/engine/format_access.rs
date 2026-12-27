// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Format-parameter accessors, resolved statically or from the dialect.

#[cfg(any(
    test,
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
))]
use super::plain_delimiter;
use super::{Engine, needs_general_parsing, needs_record_pass, skip_literal};
use crate::config::{Escape, FieldCount, FormatTag, Nulls, RecordEnding, Tail};
use crate::filter::Predicate;
use crate::format::{CsvFormat, FormatKind};
use crate::search::{Literal, count1};
#[cfg(test)]
mod remediation_tests;

impl Engine {
    // Compile-time format accessors:
    // Static formats fold `F::OPTIONS` to immediates; `Dynamic` keeps one
    // engine load. These must stay `#[inline(always)]` so the fold happens in
    // the calling kernel.

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_delimiter<F: CsvFormat>(&self) -> u8 {
        F::OPTIONS.map_or(self.dialect.delimiter, |options| options.dialect.delimiter)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(crate) fn fmt_quote<F: CsvFormat>(&self) -> u8 {
        F::OPTIONS.map_or(self.dialect.quote, |options| options.dialect.quote)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(crate) fn fmt_terminator<F: CsvFormat>(&self) -> u8 {
        self.fmt_record_ending::<F>().byte()
    }

    /// What must follow the delimiter byte for it to delimit.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_delimiter_tail<F: CsvFormat>(&self) -> Tail {
        F::OPTIONS.map_or_else(|| self.dialect.delimiter_tail(), |options| options.dialect.delimiter_tail())
    }

    /// What must follow the terminator byte for it to terminate.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_ending_tail<F: CsvFormat>(&self) -> Tail {
        F::OPTIONS.map_or_else(|| self.dialect.ending_tail(), |options| options.dialect.ending_tail())
    }

    /// Whether a `\r` before the terminator belongs to the terminator.
    ///
    /// Compare `RecordEnding`, not its byte: `Byte(b'\n')` is explicit single-
    /// byte `\n`, so a preceding `\r` stays in the field.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_strips_cr<F: CsvFormat>(&self) -> bool {
        matches!(self.fmt_record_ending::<F>(), RecordEnding::Newline | RecordEnding::CrLf)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_quoting_enabled<F: CsvFormat>(&self) -> bool {
        F::OPTIONS.map_or(self.syntax, |options| options.syntax).quoting_enabled()
    }

    /// Whether the plain borrowed kernel may run for this format.
    ///
    /// Only `skip_initial_space` rules it out outright; every dialect that once
    /// did is now either agreed with or declined per record. Static formats
    /// decide this at compile time, removing the per-record load and branch.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_plain_kernel<F: CsvFormat>(&self) -> bool {
        #[cfg(test)]
        if self.force_general_parser {
            return false;
        }
        F::OPTIONS.map_or(self.plain_kernel, |options| {
            !options.skip_initial_space && !options.dialect.multibyte()
        })
    }

    /// The byte that escapes inside an unquoted field, if this dialect has
    /// one.
    ///
    /// `None` for the dialects that escape only inside quotes, which is what
    /// lets the kernel skip the search entirely.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_unquoted_escape<F: CsvFormat>(&self) -> Option<u8> {
        self.fmt_escape::<F>().unquoted_byte()
    }

    /// Whether a record the plain kernel finished needs a pass over it.
    ///
    /// Static formats decide this at compile time, removing both passes and
    /// their guards from the kernel entirely.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_record_pass<F: CsvFormat>(&self) -> bool {
        F::OPTIONS.map_or(self.record_pass, |options| needs_record_pass(options.dialect, options.nulls))
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_general_parsing<F: CsvFormat>(&self) -> bool {
        F::OPTIONS.map_or(self.general_parsing, |options| needs_general_parsing(options.dialect, options.trim))
    }

    /// The configured NULL policy.
    ///
    /// A static format folds this to a constant, so the whole NULL check
    /// disappears from the kernel for the overwhelmingly common
    /// [`Nulls::None`] rather than costing a load and a compare per field.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_nulls<F: CsvFormat>(&self) -> Nulls {
        F::OPTIONS.map_or(self.nulls, |options| options.nulls)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_escape<F: CsvFormat>(&self) -> Escape {
        F::OPTIONS.map_or(self.dialect.escape, |options| options.dialect.escape)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_record_ending<F: CsvFormat>(&self) -> RecordEnding {
        F::OPTIONS.map_or(self.dialect.record_ending, |options| options.dialect.record_ending)
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_permits_unquoted_quotes<F: CsvFormat>(&self) -> bool {
        F::OPTIONS.map_or(self.syntax, |options| options.syntax).permits_unquoted_quotes()
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_permits_any_backslash_escape<F: CsvFormat>(&self) -> bool {
        F::OPTIONS
            .map_or(self.syntax, |options| options.syntax)
            .permits_any_backslash_escape()
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_permits_trailing_whitespace<F: CsvFormat>(&self) -> bool {
        F::OPTIONS
            .map_or(self.syntax, |options| options.syntax)
            .permits_trailing_whitespace()
    }

    /// Returns true if the parser skips ASCII spaces immediately after a field
    /// separator rather than treating them as part of the next field.
    ///
    /// A static format folds this to a constant, which lets the whole of
    /// `skip_delimiter_spaces` fall out of the record path for the formats
    /// that do not ask for it.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn fmt_skip_initial_space<F: CsvFormat>(&self) -> bool {
        F::OPTIONS.map_or(self.skip_initial_space, |options| options.skip_initial_space)
    }

    /// Selects the batched kernel delimiter for a non-comma CSV variant.
    ///
    /// Returns `Some(b'\t')`, `Some(b';')`, or `Some(b'|')` for TSV, semicolon,
    /// and pipe formats, or `None` for comma CSV and every other dialect.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn kernel_delimiter<F: CsvFormat>(&self) -> Option<u8> {
        F::OPTIONS.map_or(self.kernel_delimiter, |options| Self::tagged_kernel_delimiter(options.tag))
    }

    #[cfg(any(
        test,
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little")
    ))]
    pub(super) fn plain_delimiter<F: CsvFormat>(&self) -> Option<u8> {
        F::OPTIONS.map_or(self.plain_delimiter, |options| plain_delimiter(options.dialect))
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the fold from `F::OPTIONS` to an immediate only happens once this body is inlined into the kernel, which is the whole point of the accessor"
    )]
    pub(super) fn is_csv_format<F: CsvFormat>(&self) -> bool {
        F::OPTIONS.map_or(matches!(self.format_kind, FormatKind::Csv), |options| {
            matches!(options.tag, FormatTag::Csv)
        })
    }

    /// The literal whose absence lets whole records be skipped unparsed, or
    /// `None` when the dialect rules that shortcut out.
    ///
    /// This lives on the engine rather than being answered from a dialect the
    /// caller holds, so that a static format folds the decision to a constant
    /// instead of loading a copy the front end would otherwise have to keep.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds static format skip-literal checks into a constant bitmask test"
    )]
    pub(crate) fn skip_literal_for<'predicate, F: CsvFormat>(&self, predicate: &'predicate Predicate) -> Option<&'predicate Literal> {
        if self.field_count != FieldCount::Flexible {
            return None;
        }
        let (dialect, blank_records) = F::OPTIONS.map_or((self.dialect, self.blank_records), |options| {
            (options.dialect, options.blank_records)
        });
        skip_literal(dialect, blank_records, predicate)
    }

    #[inline]
    const fn tagged_kernel_delimiter(tag: FormatTag) -> Option<u8> {
        match tag {
            FormatTag::Tsv => Some(b'\t'),
            FormatTag::Semicolon => Some(b';'),
            FormatTag::Pipe => Some(b'|'),
            _ => None,
        }
    }

    /// Returns `true` when an eligible, quote-free skipped prefix is guaranteed
    /// to fit within the configured record, field, and field-count limits.
    ///
    /// The check is conservative: `prefix.len()` bounds both record and field
    /// bytes, and `prefix.len() < max_fields` short-circuits before counting
    /// delimiters. Returning `false` does not establish a limit error; callers
    /// fall back to ordinary parsing so exact per-field bounds are enforced.
    pub(crate) fn skipped_prefix_fits_limits(&self, prefix: &[u8]) -> bool {
        prefix.len()
            <= self
                .limits
                .max_record_bytes
                .min(self.limits.max_field_bytes)
            // #[gamma::skip(logical.or_remove_left, reason = "the delimiter count is at most the byte length, so the left alternative implies the right")]
            && (prefix.len() < self.limits.max_fields
                || count1(self.dialect.delimiter, prefix) < self.limits.max_fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BlankRecords, Dialect, FormatOptions, Limits, ParserSettings, Quoting, ReadBom, Syntax, Whitespace, WriteBom};
    use crate::format::{Csv, Dynamic};

    #[test]
    #[expect(clippy::too_many_lines, reason = "this coverage test walks many unrelated edge cases in sequence")]
    fn test_format_accessors() {
        struct MyCustomFmt;
        impl CsvFormat for MyCustomFmt {
            const OPTIONS: Option<FormatOptions> = Some(FormatOptions {
                dialect: Dialect {
                    delimiter: b'\t',
                    quote: b'\'',
                    record_ending: RecordEnding::Byte(b'\r'),
                    escape: Escape::Mysql,
                    comment: None,
                    #[cfg(any(test, feature = "multibyte"))]
                    delimiter_tail: Tail::EMPTY,
                    #[cfg(any(test, feature = "multibyte"))]
                    ending_tail: Tail::EMPTY,
                    padding: crate::emit::Padding::Kept,
                },
                syntax: Syntax::Strict,
                nulls: Nulls::None,
                trim: Whitespace::NONE,
                blank_records: BlankRecords::Preserve,
                read_bom: ReadBom::Detect,
                write_bom: WriteBom::Omit,
                quoting: Quoting::Necessary,
                skip_initial_space: true,
                tag: FormatTag::Custom,
            });
        }

        let input = b"a,b\n";
        let mut dynamic_settings = ParserSettings::unheaded(Dialect::TSV, Limits::DEFAULT);
        dynamic_settings.nulls = Nulls::PostgresCsv;
        dynamic_settings.trim = Whitespace::FIELDS;
        let engine = Engine::from_config(input, dynamic_settings);

        assert_eq!(engine.fmt_delimiter::<Csv>(), b',');
        assert_eq!(engine.fmt_delimiter::<Dynamic>(), b'\t');

        assert_eq!(engine.fmt_quote::<Csv>(), b'"');
        assert_eq!(engine.fmt_quote::<Dynamic>(), b'"');

        assert_eq!(engine.fmt_terminator::<Csv>(), b'\n');
        assert_eq!(engine.fmt_terminator::<Dynamic>(), b'\n');

        #[cfg(any(test, feature = "multibyte"))]
        {
            assert_eq!(engine.fmt_delimiter_tail::<Csv>().as_slice(), b"");
            assert_eq!(engine.fmt_delimiter_tail::<Dynamic>().as_slice(), b"");
            assert_eq!(engine.fmt_ending_tail::<Csv>().as_slice(), b"");
            assert_eq!(engine.fmt_ending_tail::<Dynamic>().as_slice(), b"");
        }
        #[cfg(not(any(test, feature = "multibyte")))]
        {
            assert!(engine.fmt_delimiter_tail::<Csv>().is_empty());
            assert!(engine.fmt_delimiter_tail::<Dynamic>().is_empty());
            assert!(engine.fmt_ending_tail::<Csv>().is_empty());
            assert!(engine.fmt_ending_tail::<Dynamic>().is_empty());
        }

        assert!(engine.fmt_strips_cr::<Csv>());
        assert!(engine.fmt_strips_cr::<Dynamic>());

        assert!(engine.fmt_quoting_enabled::<Csv>());
        assert!(engine.fmt_quoting_enabled::<Dynamic>());

        assert!(engine.fmt_plain_kernel::<Csv>());
        assert!(engine.fmt_plain_kernel::<Dynamic>());

        assert_eq!(engine.fmt_unquoted_escape::<Csv>(), None);
        assert_eq!(engine.fmt_unquoted_escape::<Dynamic>(), None);

        assert!(!engine.fmt_record_pass::<Csv>());
        assert!(engine.fmt_record_pass::<Dynamic>());

        assert!(!engine.fmt_general_parsing::<Csv>());
        assert!(!engine.fmt_general_parsing::<Dynamic>());

        assert_eq!(engine.fmt_nulls::<Csv>(), Nulls::None);
        assert_eq!(engine.fmt_nulls::<Dynamic>(), Nulls::PostgresCsv);

        assert_eq!(engine.fmt_escape::<Csv>(), Escape::DoubleQuote);
        assert_eq!(engine.fmt_escape::<Dynamic>(), Escape::DoubleQuote);

        assert_eq!(engine.fmt_record_ending::<Csv>(), RecordEnding::Newline);
        assert_eq!(engine.fmt_record_ending::<Dynamic>(), RecordEnding::Newline);

        assert!(!engine.fmt_permits_unquoted_quotes::<Csv>());
        assert!(!engine.fmt_permits_unquoted_quotes::<Dynamic>());

        assert!(!engine.fmt_permits_any_backslash_escape::<Csv>());
        assert!(!engine.fmt_permits_any_backslash_escape::<Dynamic>());

        assert!(!engine.fmt_permits_trailing_whitespace::<Csv>());
        assert!(!engine.fmt_permits_trailing_whitespace::<Dynamic>());

        assert!(!engine.fmt_skip_initial_space::<Csv>());
        assert!(!engine.fmt_skip_initial_space::<Dynamic>());

        let pred = Predicate::equals(0, "a");
        assert_eq!(engine.skip_literal_for::<Csv>(&pred).map(Literal::as_bytes), Some(&b"a"[..]));
        assert_eq!(engine.skip_literal_for::<Dynamic>(&pred).map(Literal::as_bytes), Some(&b"a"[..]));

        // Exercise dialect with unquoted escape, non-matching delimiter tail, non-matching ending tail
        let esc_dialect = Dialect {
            escape: Escape::Unquoted(b'\\'),
            delimiter: b',',
            #[cfg(any(test, feature = "multibyte"))]
            delimiter_tail: Tail::of(b",::"),
            record_ending: RecordEnding::Byte(b';'),
            #[cfg(any(test, feature = "multibyte"))]
            ending_tail: Tail::of(b";;;"),
            quote: b'\'',
            ..Dialect::default()
        };
        let mut esc_settings = ParserSettings::unheaded(esc_dialect, Limits::DEFAULT);
        esc_settings.format_tag = FormatTag::Custom;
        let esc_engine = Engine::from_config(b"a\\,b;;c", esc_settings);
        assert_eq!(esc_engine.fmt_escape::<Dynamic>(), Escape::Unquoted(b'\\'));
        #[cfg(any(test, feature = "multibyte"))]
        {
            assert_eq!(esc_engine.fmt_delimiter_tail::<Dynamic>().as_slice(), b"::");
            assert_eq!(esc_engine.fmt_ending_tail::<Dynamic>().as_slice(), b";;");
        }
        assert_eq!(esc_engine.fmt_quote::<Dynamic>(), b'\'');
        assert_eq!(esc_engine.fmt_unquoted_escape::<Dynamic>(), Some(b'\\'));
        assert_eq!(esc_engine.fmt_record_ending::<Dynamic>(), RecordEnding::Byte(b';'));
        assert_eq!(esc_engine.fmt_terminator::<Dynamic>(), b';');
        assert!(!esc_engine.fmt_strips_cr::<Dynamic>());

        // Dynamic with all Option<bool> flags as Some
        let mut full_rec_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        full_rec_settings.syntax = Syntax::Compatible(
            crate::config::Recovery::NONE
                .without(crate::config::Recovery::QUOTING)
                .union(crate::config::Recovery::UNQUOTED_QUOTES)
                .union(crate::config::Recovery::TRAILING_WHITESPACE_AFTER_QUOTE)
                .union(crate::config::Recovery::ANY_BACKSLASH_ESCAPE),
        );
        full_rec_settings.format_tag = FormatTag::Custom;
        full_rec_settings.skip_initial_space = true;
        let full_rec_engine = Engine::from_config(b"a,b\n", full_rec_settings);
        assert!(!full_rec_engine.fmt_quoting_enabled::<Dynamic>());
        assert!(full_rec_engine.fmt_permits_unquoted_quotes::<Dynamic>());
        assert!(full_rec_engine.fmt_skip_initial_space::<Dynamic>());
        assert!(full_rec_engine.fmt_permits_trailing_whitespace::<Dynamic>());
        assert!(full_rec_engine.fmt_permits_any_backslash_escape::<Dynamic>());

        // Static CsvFormat custom struct with all options
        let static_engine = Engine::from_config(b"a\tb\r", ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT));
        assert_eq!(static_engine.fmt_delimiter::<MyCustomFmt>(), b'\t');
        assert_eq!(static_engine.fmt_terminator::<MyCustomFmt>(), b'\r');
        assert_eq!(static_engine.fmt_quote::<MyCustomFmt>(), b'\'');
        assert_eq!(static_engine.fmt_record_ending::<MyCustomFmt>(), RecordEnding::Byte(b'\r'));
        assert_eq!(static_engine.fmt_escape::<MyCustomFmt>(), Escape::Mysql);
        assert_eq!(static_engine.fmt_unquoted_escape::<MyCustomFmt>(), Some(b'\\'));
        assert!(!static_engine.fmt_strips_cr::<MyCustomFmt>());
        assert!(!static_engine.fmt_plain_kernel::<MyCustomFmt>());
        assert!(static_engine.fmt_skip_initial_space::<MyCustomFmt>());
    }

    #[test]
    fn format_dependent_shortcuts_use_the_selected_static_or_dynamic_options() {
        struct Custom;
        impl CsvFormat for Custom {
            const OPTIONS: Option<FormatOptions> = Some(FormatOptions {
                dialect: Dialect {
                    delimiter: b'|',
                    quote: b'\'',
                    record_ending: RecordEnding::Byte(b';'),
                    escape: Escape::DoubleQuote,
                    comment: None,
                    #[cfg(any(test, feature = "multibyte"))]
                    delimiter_tail: Tail::EMPTY,
                    #[cfg(any(test, feature = "multibyte"))]
                    ending_tail: Tail::EMPTY,
                    padding: crate::emit::Padding::Kept,
                },
                syntax: Syntax::Strict,
                nulls: Nulls::None,
                trim: Whitespace::NONE,
                blank_records: BlankRecords::Preserve,
                read_bom: ReadBom::Detect,
                write_bom: WriteBom::Omit,
                quoting: Quoting::Necessary,
                skip_initial_space: false,
                tag: FormatTag::Custom,
            });
        }

        let predicate = Predicate::equals(0, "needle");
        let mut csv_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        csv_settings.format_tag = FormatTag::Csv;
        let csv_engine = Engine::from_config(b"", csv_settings);
        assert!(!csv_engine.fmt_record_pass::<Csv>());
        assert!(csv_engine.is_csv_format::<Csv>());
        assert!(csv_engine.is_csv_format::<Dynamic>());
        assert_eq!(
            csv_engine.skip_literal_for::<Csv>(&predicate).map(Literal::as_bytes),
            Some(&b"needle"[..])
        );
        assert_eq!(
            csv_engine.skip_literal_for::<Dynamic>(&predicate).map(Literal::as_bytes),
            Some(&b"needle"[..])
        );

        let mut custom_settings = ParserSettings::unheaded(Dialect::default(), Limits::DEFAULT);
        custom_settings.format_tag = FormatTag::Custom;
        custom_settings.blank_records = BlankRecords::Skip;
        let custom_engine = Engine::from_config(b"", custom_settings);
        assert!(!custom_engine.is_csv_format::<Custom>());
        assert!(!custom_engine.is_csv_format::<Dynamic>());
        assert!(custom_engine.skip_literal_for::<Dynamic>(&predicate).is_none());
        assert_eq!(
            custom_engine.skip_literal_for::<Custom>(&predicate).map(Literal::as_bytes),
            Some(&b"needle"[..])
        );
    }
}
