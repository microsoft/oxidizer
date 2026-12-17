// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::cell::Cell;
use core::fmt;
#[cfg(any(test, feature = "std"))]
use std::backtrace::{Backtrace, BacktraceStatus};

/// The specific structural failure behind a [`ParseError`]. Kept crate-internal;
/// callers discriminate failures through the `ParseError::is_*` predicates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ParseErrorKind {
    /// The template did not begin with `/`.
    MissingLeadingSlash,
    /// The template contained an empty path segment (e.g. `a//b`).
    EmptySegment,
    /// A `{` or `}` was unbalanced.
    UnbalancedBraces,
    /// A variable sub-template contained a nested `{` variable.
    NestedVariable,
    /// A variable had an empty field path (e.g. `{}` or `{=*}`).
    EmptyFieldPath,
    /// A field-path identifier was empty or contained invalid characters.
    InvalidFieldName,
    /// A literal contained a character outside the URI path-segment grammar, a
    /// malformed percent escape, or a misplaced `*`.
    InvalidLiteral,
    /// A `**` appeared somewhere other than the final position.
    RestNotLast,
    /// A `:` verb separator was present but the verb was empty.
    EmptyVerb,
    /// A `:` verb was not a valid path-template literal.
    InvalidVerb,
    /// More than one top-level `:` verb separator was present.
    MultipleVerbs,
    /// An affixed segment contained multiple or nested variable bindings.
    MultipleAffixBindings,
}

impl ParseErrorKind {
    const fn describe(self) -> &'static str {
        match self {
            Self::MissingLeadingSlash => "template must begin with '/'",
            Self::EmptySegment => "template contains an empty path segment",
            Self::UnbalancedBraces => "template contains unbalanced '{' or '}'",
            Self::NestedVariable => "variable sub-templates may not contain nested variables",
            Self::EmptyFieldPath => "variable has an empty field path",
            Self::InvalidFieldName => "variable field path contains an invalid identifier",
            Self::InvalidLiteral => "literal contains an invalid character or percent escape",
            Self::RestNotLast => "'**' may only appear as the final segment",
            Self::EmptyVerb => "custom verb after ':' is empty",
            Self::InvalidVerb => "custom verb after ':' is not a valid path-template literal",
            Self::MultipleVerbs => "template contains more than one ':' verb separator",
            Self::MultipleAffixBindings => "an affixed segment must contain exactly one variable binding",
        }
    }
}

/// A lazily-allocated backtrace for a [`ParseError`].
///
/// A `std::backtrace::Backtrace` is only allocated (boxed) when it
/// is actually *captured* — i.e. when `RUST_BACKTRACE` (or `RUST_LIB_BACKTRACE`)
/// is enabled. In the common case where backtraces are disabled,
/// `Backtrace::capture()` returns a disabled backtrace that carries no data, so
/// we store [`MaybeBacktrace::Disabled`] and avoid a heap allocation entirely.
/// This keeps the error path allocation-free by default while still surfacing a
/// full backtrace in `Debug` when enabled. Without the `std` feature no backtrace
/// is captured at all.
#[derive(Debug)]
enum MaybeBacktrace {
    /// A captured backtrace, boxed to keep [`ParseError`] small. Only produced
    /// when backtrace capture is enabled.
    #[cfg(any(test, feature = "std"))]
    Captured(#[expect(dead_code, reason = "captured for Debug output and RUST_BACKTRACE diagnostics")] alloc::boxed::Box<Backtrace>),
    /// Backtrace capture was disabled or unsupported, so no allocation was made.
    Disabled,
}

#[cfg(test)]
std::thread_local! {
    // Override just the next capture on the parsing thread, not the process environment.
    static NEXT_BACKTRACE: Cell<Option<Backtrace>> = const { Cell::new(None) };
}

impl MaybeBacktrace {
    /// Captures a backtrace, allocating only if capture is actually enabled.
    #[cfg(any(test, feature = "std"))]
    fn capture() -> Self {
        #[cfg(test)]
        if let Some(backtrace) = NEXT_BACKTRACE.take() {
            return Self::from_backtrace(backtrace);
        }
        Self::from_backtrace(Backtrace::capture())
    }

    /// Returns [`MaybeBacktrace::Disabled`]; backtrace capture is unavailable without `std`.
    #[cfg(not(any(test, feature = "std")))]
    #[cfg_attr(coverage_nightly, coverage(off))] // no_std-only path (AGENTS.md, "no_std Support").
    fn capture() -> Self {
        Self::Disabled
    }

    /// Wraps a `std::backtrace::Backtrace`, boxing it only when it
    /// actually captured frames.
    #[cfg(any(test, feature = "std"))]
    fn from_backtrace(backtrace: Backtrace) -> Self {
        match backtrace.status() {
            BacktraceStatus::Captured => Self::Captured(alloc::boxed::Box::new(backtrace)),
            // `Disabled`/`Unsupported` backtraces hold no frames, so there is
            // nothing worth allocating for.
            _ => Self::Disabled,
        }
    }
}

/// An error produced while parsing a [`PathTemplate`](crate::PathTemplate).
///
/// # Examples
///
/// ```
/// use http_path_template::{Grammar, PathTemplate};
///
/// let error = PathTemplate::parse("/a/**/b", Grammar::default()).expect_err("rest is not last");
/// assert!(error.is_rest_not_last());
/// assert!(!error.to_string().is_empty());
/// assert!(!format!("{error:?}").is_empty());
/// ```
#[derive(Debug)]
pub struct ParseError {
    kind: ParseErrorKind,
    #[expect(dead_code, reason = "captured for Debug output and RUST_BACKTRACE diagnostics")]
    backtrace: MaybeBacktrace,
}

impl ParseError {
    pub(crate) fn new(kind: ParseErrorKind) -> Self {
        Self {
            kind,
            backtrace: MaybeBacktrace::capture(),
        }
    }

    /// Whether the template did not begin with `/`.
    ///
    /// # Examples
    ///
    /// ```
    /// use http_path_template::{Grammar, PathTemplate};
    ///
    /// let error = PathTemplate::parse("shelves/{shelf}", Grammar::default())
    ///     .expect_err("missing leading slash");
    /// assert!(error.is_missing_leading_slash());
    /// ```
    #[must_use]
    pub const fn is_missing_leading_slash(&self) -> bool {
        matches!(self.kind, ParseErrorKind::MissingLeadingSlash)
    }

    /// Whether the template contained an empty path segment (e.g. `a//b`).
    #[must_use]
    pub const fn is_empty_segment(&self) -> bool {
        matches!(self.kind, ParseErrorKind::EmptySegment)
    }

    /// Whether a `{` or `}` was unbalanced.
    #[must_use]
    pub const fn is_unbalanced_braces(&self) -> bool {
        matches!(self.kind, ParseErrorKind::UnbalancedBraces)
    }

    /// Whether an affixed segment contained multiple or nested variable bindings.
    #[must_use]
    pub const fn is_multiple_affix_bindings(&self) -> bool {
        matches!(self.kind, ParseErrorKind::MultipleAffixBindings)
    }

    /// Whether a variable sub-template contained a nested `{` variable.
    #[must_use]
    pub const fn is_nested_variable(&self) -> bool {
        matches!(self.kind, ParseErrorKind::NestedVariable)
    }

    /// Whether a variable had an empty field path (e.g. `{}` or `{=*}`).
    #[must_use]
    pub const fn is_empty_field_path(&self) -> bool {
        matches!(self.kind, ParseErrorKind::EmptyFieldPath)
    }

    /// Whether a field-path identifier was empty or contained invalid characters.
    #[must_use]
    pub const fn is_invalid_field_name(&self) -> bool {
        matches!(self.kind, ParseErrorKind::InvalidFieldName)
    }

    /// Whether a literal contained an invalid character, malformed percent
    /// escape, or misplaced `*`.
    #[must_use]
    pub const fn is_invalid_literal(&self) -> bool {
        matches!(self.kind, ParseErrorKind::InvalidLiteral)
    }

    /// Whether a `**` appeared somewhere other than the final position.
    #[must_use]
    pub const fn is_rest_not_last(&self) -> bool {
        matches!(self.kind, ParseErrorKind::RestNotLast)
    }

    /// Whether a `:` verb separator was present but the verb was empty.
    #[must_use]
    pub const fn is_empty_verb(&self) -> bool {
        matches!(self.kind, ParseErrorKind::EmptyVerb)
    }

    /// Whether a `:` verb was not a valid path-template literal.
    #[must_use]
    pub const fn is_invalid_verb(&self) -> bool {
        matches!(self.kind, ParseErrorKind::InvalidVerb)
    }

    /// Whether more than one top-level `:` verb separator was present.
    #[must_use]
    pub const fn is_multiple_verbs(&self) -> bool {
        matches!(self.kind, ParseErrorKind::MultipleVerbs)
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind.describe())
    }
}

impl core::error::Error for ParseError {}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;
    use crate::{Grammar, PathTemplate};

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Debug-formatting a captured Backtrace symbolicates frames via getcwd, unsupported under Miri isolation"
    )]
    fn parse_error_reports_captured_backtrace() {
        let backtrace = Backtrace::force_capture();
        let expected = format!("ParseError {{ kind: MissingLeadingSlash, backtrace: Captured({backtrace:?}) }}");
        NEXT_BACKTRACE.set(Some(backtrace));
        let error = PathTemplate::parse("missing-slash", Grammar::default()).unwrap_err();
        assert_eq!(format!("{error:?}"), expected);
    }

    #[test]
    fn parse_error_reports_disabled_backtrace() {
        NEXT_BACKTRACE.set(Some(Backtrace::disabled()));
        let error = PathTemplate::parse("missing-slash", Grammar::default()).unwrap_err();
        assert_eq!(
            format!("{error:?}"),
            "ParseError { kind: MissingLeadingSlash, backtrace: Disabled }"
        );
    }
}
