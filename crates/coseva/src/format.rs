// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compile-time format specialization.
//!
//! A [`CsvFormat`] names the format a parser reads at the type level.
//! The trait carries an optional compile-time value, so one kernel serves both cases.
//! [`Csv`] and other static formats supply `Some(..)` so every parameter folds to a constant.
//! [`Dynamic`] supplies `None`, so the kernel loads each parameter from the engine at run time.
//!
//! A parser built from runtime configuration classifies itself once at construction and runs the specialized kernel for CSV and TSV automatically.
//! Naming a format type is necessary only for a custom format that the classifier cannot recognize.

#[cfg(any(test, feature = "multibyte"))]
use crate::config::Tail;
use crate::config::{Dialect, Escape, FormatOptions, FormatTag, ParserSettings, RecordEnding, Syntax, Whitespace};

/// A CSV format that can be known at compile time.
///
/// Generic code writes bounds against this trait so it covers both static and dynamic formats.
/// [`Dynamic`] implements it with `None`, and [`csv_format!`](crate::csv_format) declares types that implement it with `Some`.
///
/// ```
/// use coseva::config::FormatOptions;
/// use coseva::csv_format;
///
/// csv_format! {
///     pub struct Pipes = FormatOptions::CSV.delimiter(b'|');
/// }
/// ```
pub trait CsvFormat {
    /// The format when it is known at compile time.
    ///
    /// `None` selects runtime configuration.
    /// In that mode, the parser reads its configuration at run time and nothing folds.
    const OPTIONS: Option<FormatOptions>;
}

/// A format whose value is known at compile time.
///
/// This trait separates a declared format from [`Dynamic`] so a constructor can require one without taking a format argument.
/// Declare a static format with [`csv_format!`](crate::csv_format).
/// Implementing this trait by hand is unsupported, and it is public only because the macro expands in the calling crate.
/// A static-format constructor makes sure at compile time that [`FORMAT`](StaticFormat::FORMAT) is usable and [`CsvFormat::OPTIONS`] equals `Some(FORMAT)`.
/// A hand-written implementation that breaks either rule fails to compile.
/// For a worked example, see [`crate::csv_format`].
pub trait StaticFormat: CsvFormat + sealed::Sealed {
    /// The compile-time format value.
    const FORMAT: FormatOptions;
}

#[doc(hidden)]
pub mod sealed {
    /// Marks a type declared by `csv_format!`.
    ///
    /// Public only because the macro expands in the calling crate.
    /// Implementing this trait by hand is unsupported.
    pub trait Sealed {}
}

/// Format for `F`, tested at compile time when the calling constructor compiles.
///
/// `csv_format!` tests a format when declaring it, but a hand-written [`StaticFormat`] implementation can skip that test.
/// It can also give `OPTIONS` a different value than `FORMAT`.
/// Every static-format constructor reads its format through this function so either mistake causes a compile error.
pub(crate) const fn validated<F: StaticFormat>() -> FormatOptions {
    const {
        if let Some(reason) = static_invalidity(F::FORMAT, F::OPTIONS) {
            reject(reason);
        }
    }
    F::FORMAT
}

/// Fails const evaluation with `reason`.
///
/// With `#[track_caller]`, the compiler reports the failure at the call in [`validated`] rather than inside `panic!` in `core`.
/// A toolchain can omit `core` source, so reporting at [`validated`] keeps diagnostics consistent everywhere.
#[track_caller]
#[expect(clippy::panic, reason = "only ever evaluated at compile time, where a panic is a compile error")]
const fn reject(reason: &str) -> ! {
    panic!("{}", reason)
}

/// Why `F` cannot be used, or `None` when it can.
const fn static_invalidity(format: FormatOptions, options: Option<FormatOptions>) -> Option<&'static str> {
    if let Some(reason) = format.invalidity() {
        return Some(reason);
    }
    match options {
        Some(options) if same_format(options, format) => None,
        _ => Some("a `StaticFormat` must have `CsvFormat::OPTIONS` equal to `Some(FORMAT)`"),
    }
}

/// Whether `a` and `b` describe the same format, usable inside a `const` block.
///
/// Like `==`, this ignores which built-in name produced a value and compares the fields read by parsers and emitters.
#[expect(
    clippy::unneeded_field_pattern,
    reason = "naming every field makes a new one a compile error here rather than a field silently left out of the comparison"
)]
pub(crate) const fn same_format(a: FormatOptions, b: FormatOptions) -> bool {
    let FormatOptions {
        dialect,
        trim,
        blank_records,
        read_bom,
        write_bom,
        syntax,
        nulls,
        quoting,
        skip_initial_space,
        tag: _,
    } = a;
    same_dialect(dialect, b.dialect)
        && same_trim(trim, b.trim)
        && blank_records as u8 == b.blank_records as u8
        && read_bom as u8 == b.read_bom as u8
        && write_bom as u8 == b.write_bom as u8
        && same_syntax(syntax, b.syntax)
        && nulls as u8 == b.nulls as u8
        && quoting as u8 == b.quoting as u8
        && skip_initial_space == b.skip_initial_space
}

const fn same_dialect(a: Dialect, b: Dialect) -> bool {
    let Dialect {
        delimiter,
        quote,
        record_ending,
        escape,
        comment,
        #[cfg(any(test, feature = "multibyte"))]
        delimiter_tail,
        #[cfg(any(test, feature = "multibyte"))]
        ending_tail,
        padding,
    } = a;
    // Without the `multibyte` feature, every delimiter and record ending is
    // a single byte, so there is no tail to compare.
    #[cfg(any(test, feature = "multibyte"))]
    if !same_tail(delimiter_tail, b.delimiter_tail) || !same_tail(ending_tail, b.ending_tail) {
        return false;
    }
    delimiter == b.delimiter
        && quote == b.quote
        && same_record_ending(record_ending, b.record_ending)
        && same_escape(escape, b.escape)
        && same_byte(comment, b.comment)
        && padding as u8 == b.padding as u8
}

const fn same_record_ending(a: RecordEnding, b: RecordEnding) -> bool {
    match (a, b) {
        (RecordEnding::Newline, RecordEnding::Newline) | (RecordEnding::CrLf, RecordEnding::CrLf) => true,
        (RecordEnding::Byte(a), RecordEnding::Byte(b)) => a == b,
        (RecordEnding::Newline | RecordEnding::CrLf | RecordEnding::Byte(_), _) => false,
    }
}

const fn same_escape(a: Escape, b: Escape) -> bool {
    match (a, b) {
        (Escape::DoubleQuote, Escape::DoubleQuote) | (Escape::Mysql, Escape::Mysql) => true,
        (Escape::Backslash(a), Escape::Backslash(b)) | (Escape::Unquoted(a), Escape::Unquoted(b)) => a == b,
        (Escape::DoubleQuote | Escape::Mysql | Escape::Backslash(_) | Escape::Unquoted(_), _) => false,
    }
}

const fn same_byte(a: Option<u8>, b: Option<u8>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a == b,
        (None | Some(_), _) => false,
    }
}

#[cfg(any(test, feature = "multibyte"))]
const fn same_tail(a: Tail, b: Tail) -> bool {
    let (a_bytes, b_bytes) = (a.as_slice(), b.as_slice());
    if a.width() != b.width() || a_bytes.len() != b_bytes.len() {
        return false;
    }
    let mut at = 0;
    while at < a_bytes.len() {
        if a_bytes[at] != b_bytes[at] {
            return false;
        }
        at += 1;
    }
    true
}

const fn same_trim(a: Whitespace, b: Whitespace) -> bool {
    a.applies(false, false) == b.applies(false, false)
        && a.applies(false, true) == b.applies(false, true)
        && a.applies(true, false) == b.applies(true, false)
        && a.applies(true, true) == b.applies(true, true)
}

const fn same_syntax(a: Syntax, b: Syntax) -> bool {
    match (a, b) {
        (Syntax::Strict, Syntax::Strict) => true,
        (Syntax::Compatible(_), Syntax::Compatible(_)) => {
            a.quoting_enabled() == b.quoting_enabled()
                && a.permits_unquoted_quotes() == b.permits_unquoted_quotes()
                && a.permits_any_backslash_escape() == b.permits_any_backslash_escape()
                && a.permits_trailing_whitespace() == b.permits_trailing_whitespace()
        }
        (Syntax::Strict | Syntax::Compatible(_), _) => false,
    }
}

/// Runtime-configured format marker.
///
/// The format configuration lives inside the built parser, so this marker takes zero bytes.
/// For a worked example, see [`crate::stream::adapters::SliceReader::with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Dynamic;

impl CsvFormat for Dynamic {
    const OPTIONS: Option<FormatOptions> = None;
}

/// Declare a type naming a CSV format known at compile time.
///
/// Each entry has the form `[attributes] [visibility] struct Name = options;` and declares a unit struct implementing [`StaticFormat`].
/// Entry attributes apply to the struct, and `#[cfg(...)]` attributes also gate every generated item for that entry.
/// You can omit the `struct` keyword, as in `pub Upstream = options;`, which earlier releases required.
///
/// The macro tests the format when declaring it.
/// An unusable format, such as a delimiter equal to the quote byte, fails to compile instead of failing when a parser is constructed.
/// This macro is the supported way to obtain a [`StaticFormat`].
///
/// ```
/// use coseva::config::{FormatOptions, ParseOptions};
/// use coseva::csv_format;
/// use coseva::stream::adapters::SliceReader;
///
/// csv_format! {
///     /// The export format our upstream system produces.
///     pub struct Upstream = FormatOptions::CSV.delimiter(b'|').quote(b'\'');
///     /// Only declared, with all its trait impls, on Windows.
///     #[cfg(windows)]
///     pub struct WindowsExport = FormatOptions::EXCEL;
/// }
///
/// let mut reader =
///     SliceReader::<Upstream>::new(b"city|pop\n'Boston, MA'|650706\n", ParseOptions::new())?;
/// let mut line = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected a record"))?;
/// assert_eq!(line.record()?.get(0), Some(&b"Boston, MA"[..]));
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// Declaring an unusable format is a compile error:
///
/// ```compile_fail
/// use coseva::config::FormatOptions;
/// use coseva::csv_format;
///
/// csv_format! {
///     pub struct Broken = FormatOptions::CSV.delimiter(b'"');
/// }
/// ```
#[macro_export]
macro_rules! csv_format {
    // One entry. The first bracket holds the attributes not yet sorted, the
    // second the `cfg` ones among them, the third all of them.
    (@entry [#[cfg $($cfg:tt)*] $($pending:tt)*] [$($cfgs:tt)*] $($entry:tt)*) => {
        $crate::csv_format!(@entry [$($pending)*] [$($cfgs)* #[cfg $($cfg)*]] $($entry)*);
    };
    (@entry [#[$($attr:tt)*] $($pending:tt)*] [$($cfgs:tt)*] $($entry:tt)*) => {
        $crate::csv_format!(@entry [$($pending)*] [$($cfgs)*] $($entry)*);
    };
    (@entry [] [$($cfgs:tt)*] [$($attrs:tt)*]
        $vis:vis struct $name:ident = $options:expr;
    ) => {
        $($attrs)*
        #[derive(
            ::core::fmt::Debug,
            ::core::clone::Clone,
            ::core::marker::Copy,
            ::core::default::Default,
            ::core::cmp::PartialEq,
            ::core::cmp::Eq,
            ::core::hash::Hash,
            ::core::cmp::PartialOrd,
            ::core::cmp::Ord
        )]
        $vis struct $name;

        $($cfgs)*
        impl $crate::format::CsvFormat for $name {
            const OPTIONS: ::core::option::Option<$crate::config::FormatOptions> =
                ::core::option::Option::Some($options);
        }

        $($cfgs)*
        impl $crate::format::sealed::Sealed for $name {}

        $($cfgs)*
        impl $crate::format::StaticFormat for $name {
            const FORMAT: $crate::config::FormatOptions = $options;
        }

        // A free `const` item is evaluated eagerly, where an associated one
        // would only be checked if something referenced it -- which nothing
        // does, so the format would go unvalidated.
        $($cfgs)*
        const _: () = match $options.invalidity() {
            ::core::option::Option::Some(reason) => ::core::panic!("{}", reason),
            ::core::option::Option::None => (),
        };
    };
    (@entry [] [$($cfgs:tt)*] [$($attrs:tt)*] $vis:vis $name:ident = $options:expr;) => {
        $crate::csv_format!(@entry [] [$($cfgs)*] [$($attrs)*] $vis struct $name = $options;);
    };
    // Each entry expands on its own, so a long invocation does not nest
    // deeper than its longest entry.
    ($(
        $(#[$($attr:tt)*])*
        $vis:vis $keyword_or_name:ident $($name:ident)? = $options:expr;
    )+) => {$(
        $crate::csv_format!(
            @entry [$(#[$($attr)*])*] [] [$(#[$($attr)*])*]
            $vis $keyword_or_name $($name)? = $options;
        );
    )+};
}

csv_format! {
    /// Standard comma-separated values, specialized at compile time.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct Csv = FormatOptions::CSV;
    /// Tab-separated values, specialized at compile time.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct Tsv = FormatOptions::TSV;
    /// Semicolon-separated values, specialized at compile time.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct Semicolon = FormatOptions::SEMICOLON;
    /// Pipe-delimited values, specialized at compile time.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct Pipe = FormatOptions::PIPE;
    /// Comma-separated values with backslash escaping.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct BackslashCsv = FormatOptions::BACKSLASH_CSV;
    /// Tab-separated values with backslash escaping.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct BackslashTsv = FormatOptions::BACKSLASH_TSV;
    /// CSV with `#` comments and skipped physical blank lines.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct CommentedCsv = FormatOptions::COMMENTED_CSV;
    /// CSV with surrounding ASCII whitespace removed from all fields.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct TrimmedCsv = FormatOptions::TRIMMED_CSV;
    /// CSV that ignores spaces immediately following delimiters.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct PythonCsv = FormatOptions::PYTHON_CSV;
    /// Python `csv` with `quoting=QUOTE_NONE` and `escapechar='\\'`.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct PythonEscaped = FormatOptions::PYTHON_ESCAPED;
    /// Strict RFC 4180 with mandatory CRLF record terminators.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct Rfc4180 = FormatOptions::RFC4180;
    /// Excel-compatible CRLF records.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct Excel = FormatOptions::EXCEL;
    /// `PostgreSQL` `COPY ... CSV`, where an unquoted empty field is NULL.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct PostgresCopyCsv = FormatOptions::POSTGRES_COPY_CSV;
    /// `MySQL` text export with backslash escapes and `\N` NULL fields.
    /// For a worked example, see [`crate::stream::adapters::SliceReader::new`].
    pub struct Mysql = FormatOptions::MYSQL;
}

// ── automatic specialization ────────────────────────────────────────────────

/// Built-in format classification for parser configuration.
///
/// Computed once during parser construction so runtime configuration still runs specialized kernels for CSV and TSV.
/// `Other` covers every other format and runs the runtime-configured kernel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FormatKind {
    Csv,
    Tsv,
    Other,
}

/// Whether `options` matches `settings` on every field read by parsing: dialect, syntax, NULL policy, trim policy, blank-record handling, and the initial-space rule.
/// This is the soundness condition for substituting a static format for runtime configuration.
#[expect(
    clippy::unneeded_field_pattern,
    reason = "naming every field here makes a new `ParserSettings` field a compile error rather than a silently unchecked one; misclassification would cause a silently wrong parse"
)]
fn agrees(options: FormatOptions, settings: &ParserSettings) -> bool {
    let ParserSettings {
        dialect,
        syntax,
        nulls,
        trim,
        blank_records,
        skip_initial_space,
        // Answered by the tag when there is one; this is the fallback that
        // decides what an untagged format really is.
        format_tag: _,
        // Read by the engine directly, never through a `fmt_*` accessor, so
        // they are the same values whichever format parameter is in play.
        limits: _,
        field_count: _,
        headers: _,
        bom: _,
        buffer_capacity: _,
        // A static format folds the kernel decision at compile time, so it
        // cannot honour a request to force the general parser. Declining to
        // recognize the format sends the parser down the runtime-configured
        // path, which can.
        #[cfg(any(test, feature = "test-util"))]
            force_general_parser: _,
    } = settings;

    #[cfg(any(test, feature = "test-util"))]
    if settings.force_general_parser {
        return false;
    }

    options.dialect == *dialect
        && options.syntax == *syntax
        && options.nulls == *nulls
        && options.trim == *trim
        && options.blank_records == *blank_records
        && options.skip_initial_space == *skip_initial_space
}

impl FormatKind {
    /// Classify parser configuration.
    ///
    /// Only CSV and TSV receive specialized kernels.
    /// Every other format parses correctly without constant folding.
    pub(crate) fn of(settings: &ParserSettings) -> Self {
        match settings.format_tag {
            // A built-in already knows what it is, so no comparison is needed.
            FormatTag::Csv => Self::Csv,
            FormatTag::Tsv => Self::Tsv,
            // Built-ins with no kernel of their own. Naming them individually
            // rather than using a wildcard makes a new built-in a compile
            // error here, so it must be classified deliberately.
            FormatTag::Semicolon
            | FormatTag::Pipe
            | FormatTag::BackslashCsv
            | FormatTag::BackslashTsv
            | FormatTag::CommentedCsv
            | FormatTag::TrimmedCsv
            | FormatTag::PythonCsv
            | FormatTag::PythonEscaped
            | FormatTag::Rfc4180
            | FormatTag::Excel
            | FormatTag::PostgresCopyCsv
            | FormatTag::Mysql => Self::Other,
            // Assembled by a caller, or a built-in that has been modified
            // since. Only the fields can say what it is now: a built-in
            // retargeted at another format's delimiter really is that format.
            FormatTag::Custom => Self::by_comparison(settings),
        }
    }

    /// Classify untagged configuration by comparing every field that parsing reads.
    fn by_comparison(settings: &ParserSettings) -> Self {
        if Csv::OPTIONS.is_some_and(|options| agrees(options, settings)) {
            Self::Csv
        } else if Tsv::OPTIONS.is_some_and(|options| agrees(options, settings)) {
            Self::Tsv
        } else {
            Self::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Csv, CsvFormat, FormatKind, StaticFormat, agrees, same_format, sealed, static_invalidity};
    use crate::config::{
        BlankRecords, Escape, FormatOptions, FormatTag, Limits, Nulls, ParserSettings, Quoting, ReadBom, RecordEnding, Recovery, Syntax,
        Whitespace, WriteBom,
    };

    /// Build the parser configuration for `options`.
    fn settings(options: FormatOptions) -> ParserSettings {
        let mut settings = ParserSettings::headed(options.dialect, Limits::DEFAULT);
        settings.trim = options.trim;
        settings.blank_records = options.blank_records;
        settings.syntax = options.syntax;
        settings.nulls = options.nulls;
        settings.skip_initial_space = options.skip_initial_space;
        settings.format_tag = options.tag;
        settings
    }

    #[test]
    fn static_validation_rejects_missing_inconsistent_and_invalid_options() {
        const fn invalidity<F: StaticFormat>() -> Option<&'static str> {
            static_invalidity(F::FORMAT, F::OPTIONS)
        }

        struct Manual<const MODE: u8>;

        impl<const MODE: u8> CsvFormat for Manual<MODE> {
            const OPTIONS: Option<FormatOptions> = match MODE {
                0 => None,
                1 => Some(FormatOptions::TSV),
                _ => Some(Self::FORMAT),
            };
        }

        impl<const MODE: u8> sealed::Sealed for Manual<MODE> {}

        impl<const MODE: u8> StaticFormat for Manual<MODE> {
            const FORMAT: FormatOptions = if MODE == 2 {
                FormatOptions::CSV.delimiter(b'"')
            } else {
                FormatOptions::CSV
            };
        }

        assert_eq!(invalidity::<Csv>(), None);
        for reason in [invalidity::<Manual<0>>(), invalidity::<Manual<1>>()] {
            assert_eq!(
                reason,
                Some("a `StaticFormat` must have `CsvFormat::OPTIONS` equal to `Some(FORMAT)`")
            );
        }
        assert_eq!(invalidity::<Manual<2>>(), Manual::<2>::FORMAT.invalidity());
    }

    #[test]
    #[should_panic(expected = "inconsistent static format")]
    fn rejected_static_formats_preserve_the_validation_reason() {
        super::reject("inconsistent static format");
    }

    #[test]
    fn the_built_in_shapes_classify_as_themselves() {
        assert_eq!(FormatKind::of(&settings(FormatOptions::CSV)), FormatKind::Csv);
        assert_eq!(FormatKind::of(&settings(FormatOptions::TSV)), FormatKind::Tsv);
    }

    /// Anything one setting away from a built-in must fall back.
    ///
    /// This is the whole safety property. The substitution is silent, so a
    /// classifier that says `Csv` for settings that are not CSV produces a
    /// wrong parse with no error anywhere. Each case below differs from a
    /// built-in in exactly one field the comparison covers.
    #[test]
    fn one_setting_away_from_a_built_in_is_not_that_built_in() {
        let cases = [
            ("delimiter", FormatOptions::CSV.delimiter(b'^')),
            ("quote", FormatOptions::CSV.quote(b'\'')),
            ("escape", FormatOptions::CSV.escape(Escape::Backslash(b'\\'))),
            ("trim", FormatOptions::CSV.trim(Whitespace::ALL)),
            ("blank_records", FormatOptions::CSV.blank_records(BlankRecords::Skip)),
            ("syntax", FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE))),
            ("nulls", FormatOptions::CSV.nulls(Nulls::Mysql)),
            (
                "skip_initial_space",
                FormatOptions::CSV.initial_space(crate::config::InitialSpace::Skip),
            ),
        ];

        for (field, options) in cases {
            assert_eq!(
                FormatKind::of(&settings(options)),
                FormatKind::Other,
                "settings differing from CSV in {field} were classified as a built-in format, \
                 so they would silently run that format's kernel"
            );
        }
    }

    #[test]
    fn one_setting_away_from_tsv_is_not_tsv() {
        for options in [
            FormatOptions::TSV.trim(Whitespace::ALL),
            FormatOptions::TSV.nulls(Nulls::Mysql),
            FormatOptions::TSV.quote(b'\''),
        ] {
            assert_eq!(FormatKind::of(&settings(options)), FormatKind::Other);
        }
    }

    /// Classification follows the settings, not the name they were built from.
    ///
    /// TSV differs from CSV only in its delimiter, so tab-separated options
    /// retargeted at a comma really are CSV and running the CSV kernel for
    /// them is correct rather than a leak.
    #[test]
    fn tsv_retargeted_at_a_comma_is_csv() {
        assert_eq!(FormatKind::of(&settings(FormatOptions::TSV.delimiter(b','))), FormatKind::Csv);
    }

    /// The formats the engine deliberately does not specialize.
    #[test]
    fn unspecialized_built_ins_fall_back_rather_than_borrowing_a_kernel() {
        for options in [FormatOptions::SEMICOLON, FormatOptions::PIPE] {
            assert_eq!(FormatKind::of(&settings(options)), FormatKind::Other);
        }
    }

    #[test]
    fn agreement_is_reflexive_for_every_built_in() {
        for options in [
            FormatOptions::CSV,
            FormatOptions::TSV,
            FormatOptions::SEMICOLON,
            FormatOptions::PIPE,
        ] {
            assert!(agrees(options, &settings(options)));
        }
    }

    /// Every built-in format, so the tests below cannot silently skip one.
    const BUILT_INS: [(&str, FormatOptions); 14] = [
        ("CSV", FormatOptions::CSV),
        ("TSV", FormatOptions::TSV),
        ("SEMICOLON", FormatOptions::SEMICOLON),
        ("PIPE", FormatOptions::PIPE),
        ("BACKSLASH_CSV", FormatOptions::BACKSLASH_CSV),
        ("BACKSLASH_TSV", FormatOptions::BACKSLASH_TSV),
        ("COMMENTED_CSV", FormatOptions::COMMENTED_CSV),
        ("TRIMMED_CSV", FormatOptions::TRIMMED_CSV),
        ("PYTHON_CSV", FormatOptions::PYTHON_CSV),
        ("PYTHON_ESCAPED", FormatOptions::PYTHON_ESCAPED),
        ("RFC4180", FormatOptions::RFC4180),
        ("EXCEL", FormatOptions::EXCEL),
        ("POSTGRES_COPY_CSV", FormatOptions::POSTGRES_COPY_CSV),
        ("MYSQL", FormatOptions::MYSQL),
    ];

    /// The tag is only ever an accelerator. If a built-in were tagged as a
    /// format it does not actually describe, it would silently run that
    /// format's kernel over input it does not match, so the fast answer must
    /// equal the answer the field comparison gives.
    #[test]
    fn every_built_ins_tag_agrees_with_comparing_its_fields() {
        for (name, options) in BUILT_INS {
            let settings = settings(options);
            assert_ne!(
                settings.format_tag,
                FormatTag::Custom,
                "{name} lost its tag, so it pays for classification it does not need"
            );
            assert_eq!(
                FormatKind::of(&settings),
                FormatKind::by_comparison(&settings),
                "the tag on {name} classifies it differently from its own fields,                  so it would run the wrong kernel"
            );
        }
    }

    /// A modified built-in is no longer the format it was named after, so it
    /// must fall back to the fields rather than keep a now-wrong tag.
    #[test]
    fn a_setter_drops_the_tag() {
        for (name, options) in BUILT_INS {
            assert_eq!(
                options.delimiter(b'~').tag,
                FormatTag::Custom,
                "{name} kept its tag after being retargeted at another delimiter"
            );
        }
    }

    /// The tag records how a value was spelled, not what it means, so it must
    /// not affect equality; formats rebuilt field by field, as when restored
    /// from an index, still have to equal the built-in they describe.
    #[test]
    fn the_tag_does_not_affect_equality() {
        for (name, options) in BUILT_INS {
            let rebuilt = options.delimiter(options.dialect.delimiter);
            assert_eq!(rebuilt.tag, FormatTag::Custom);
            assert_eq!(rebuilt, options, "{name} stopped equalling its own rebuild");
            assert_eq!(
                FormatKind::of(&settings(rebuilt)),
                FormatKind::of(&settings(options)),
                "{name} classified differently once rebuilt, so an equal format                  would parse by a different kernel"
            );
        }
    }

    /// The const comparison a static-format constructor checks `OPTIONS`
    /// against `FORMAT` with must give the answer `==` gives, or it would
    /// reject a consistent format or accept one whose kernel and engine
    /// disagree.
    #[test]
    fn same_format_agrees_with_equality() {
        let base = FormatOptions::CSV;
        let mut formats: Vec<FormatOptions> = BUILT_INS.iter().map(|&(_, o)| o).collect();
        formats.extend([
            base.delimiter(b'^'),
            base.quote(b'\''),
            base.record_ending(RecordEnding::CrLf),
            base.record_ending(RecordEnding::Byte(b';')),
            base.record_ending(RecordEnding::Byte(b'~')),
            base.escape(Escape::Backslash(b'\\')),
            base.escape(Escape::Backslash(b'^')),
            base.escape(Escape::Unquoted(b'\\')),
            base.escape(Escape::Mysql),
            base.comment(Some(b'#')),
            base.comment(Some(b';')),
            base.trim(Whitespace::FIELDS),
            base.trim(Whitespace::HEADERS),
            base.trim(Whitespace::ALL),
            base.trim(Whitespace::ALL.unquoted_only()),
            base.blank_records(BlankRecords::Skip),
            base.read_bom(ReadBom::Reject),
            base.write_bom(WriteBom::Emit),
            base.syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
            base.syntax(Syntax::Compatible(Recovery::NONE)),
            base.syntax(Syntax::Compatible(Recovery::NONE.union(crate::config::Recovery::QUOTING))),
            base.syntax(Syntax::Compatible(
                Recovery::PERMISSIVE.without(crate::config::Recovery::TRAILING_WHITESPACE_AFTER_QUOTE),
            )),
            base.nulls(Nulls::Mysql),
            base.quoting(Quoting::Always),
            base.initial_space(crate::config::InitialSpace::Skip),
        ]);
        #[cfg(any(test, feature = "multibyte"))]
        formats.extend([
            base.delimiter_sequence(b"||"),
            base.delimiter_sequence(b"|~"),
            base.delimiter_sequence(b"|~|"),
            base.record_ending_sequence(b"\r\n\r\n"),
        ]);

        for a in &formats {
            for b in &formats {
                assert_eq!(same_format(*a, *b), a == b, "{a:?} against {b:?}");
            }
        }
    }

    #[test]
    #[cfg(any(test, feature = "test-util"))]
    fn force_general_parser_disagrees() {
        let mut s = settings(FormatOptions::CSV);
        s.force_general_parser = true;
        assert!(!agrees(FormatOptions::CSV, &s));
    }
}
