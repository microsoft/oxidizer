// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-process tests for the diagnostics delegated through the proc-macro shims.

use std::ops::Range;

use ohno_macros_impl::{derive_error, error as expand_error_attribute};
use proc_macro2::{TokenStream, TokenTree};
use syn::LitStr;

/// A macro-owned diagnostic and the source range that it marks.
#[derive(Debug, Eq, PartialEq)]
struct Diagnostic {
    /// The literal text emitted by `compile_error!`.
    message: String,
    /// The byte range covered by the diagnostic span.
    range: Range<usize>,
}

/// Parses a test input into the token form accepted by the macro implementation.
fn tokens(input: &str) -> TokenStream {
    input.parse().expect("test input must parse as a token stream")
}

/// Expands a direct derive input and returns only its diagnostics.
fn derive_diagnostic(input: &str) -> Diagnostic {
    let output = derive_error(tokens(input));
    diagnostic(output).expect("derive output must contain a compile_error")
}

/// Runs the attribute rewrite and subsequent derive expansion.
fn attribute_diagnostic(input: &str) -> Diagnostic {
    let expanded = expand_error_attribute(TokenStream::new(), tokens(input));
    if let Some(emitted) = diagnostic(expanded.clone()) {
        return emitted;
    }

    let output = derive_error(expanded);
    diagnostic(output).expect("derive output must contain a compile_error")
}

/// Extracts the first top-level `compile_error!` emitted by a macro.
#[expect(clippy::panic, reason = "malformed compile_error output is a test failure in the token parser")]
fn diagnostic(tokens: TokenStream) -> Option<Diagnostic> {
    let mut tokens = tokens.into_iter();

    loop {
        let token = tokens.next()?;
        let TokenTree::Ident(ident) = token else {
            continue;
        };
        if ident != "compile_error" {
            continue;
        }

        assert!(matches!(tokens.next(), Some(TokenTree::Punct(punct)) if punct.as_char() == '!'));
        let Some(TokenTree::Group(group)) = tokens.next() else {
            panic!("compile_error must contain a token group");
        };
        let message: LitStr =
            syn::parse2(group.stream()).unwrap_or_else(|error| panic!("compile_error must contain a string literal: {error}"));

        // Syn stores the first input token's span on `compile_error` and the
        // last input token's span on the message. Both endpoints reconstruct
        // the source range for multi-token diagnostics.
        // https://docs.rs/syn/3.0.9/src/syn/error.rs.html#360-406
        return Some(Diagnostic {
            message: message.value(),
            range: ident.span().byte_range().start..message.span().byte_range().end,
        });
    }
}

/// Asserts a diagnostic's message and source range.
#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
fn assert_diagnostic(actual: &Diagnostic, input: &str, range_text: &str, occurrence: usize, message: &str) {
    let start = input.match_indices(range_text).nth(occurrence).map(|(index, _)| index).unwrap();
    assert_eq!(
        actual,
        &Diagnostic {
            message: message.to_owned(),
            range: start..start + range_text.len(),
        },
        "input: {input}"
    );
}

/// Expands the attribute and asserts one diagnostic.
fn assert_attribute_diagnostic(input: &str, range_text: &str, occurrence: usize, message: &str) {
    assert_diagnostic(&attribute_diagnostic(input), input, range_text, occurrence, message);
}

/// Expands the derive and asserts one diagnostic.
fn assert_derive_diagnostic(input: &str, range_text: &str, occurrence: usize, message: &str) {
    assert_diagnostic(&derive_diagnostic(input), input, range_text, occurrence, message);
}

#[test]
fn display_reports_raw_identifier_spelling() {
    assert_attribute_diagnostic(
        r#"
#[display("bad: {typ}")]
struct RawIdentifierFieldError {
    r#type: String,
}"#,
        r#""bad: {typ}""#,
        0,
        "unknown field `typ` in `#[display(...)]`, available fields: `r#type`",
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe proc-macro diagnostic formatting test is covered natively; other Miri tests in this target exercise ohno_macros_impl"
)]
fn display_reports_unknown_fields_at_their_source_terms() {
    assert_attribute_diagnostic(
        r#"
#[display("bad path: {pth}")]
struct NamedPlaceholderError {
    path: String,
    code: i32,
}"#,
        r#""bad path: {pth}""#,
        0,
        "unknown field `pth` in `#[display(...)]`, available fields: `path`, `code`",
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad: {}", cnt * 2)]
struct BinaryRootError {
    count: u32,
}"#,
        "cnt",
        0,
        "unknown field `cnt` in `#[display(...)]`, available fields: `count`",
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad path: {}", pth.display())]
struct PositionalRootError {
    path: String,
    code: i32,
}"#,
        "pth",
        0,
        "unknown field `pth` in `#[display(...)]`, available fields: `path`, `code`",
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad path: {1}")]
struct InjectedIndexError(String);"#,
        r#""bad path: {1}""#,
        0,
        "unknown field `1` in `#[display(...)]`, available fields: `0`",
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe proc-macro diagnostic formatting test is covered natively; other Miri tests in this target exercise ohno_macros_impl"
)]
fn display_rejects_self_prefixes_and_unsupported_roots() {
    let unsupported = "`#[display(...)]` positional arguments are implicitly scoped to `self`, \
         so each argument must be rooted in a field or method of `self`";
    let self_prefixed = "`#[display(...)]` positional arguments are implicitly scoped to `self`, \
         so a field is referenced by its bare name, without a `self.` prefix";
    assert_attribute_diagnostic(
        r#"
#[display("bad path: {}", self.path.display())]
struct PrefixedError {
    path: String,
}"#,
        "self",
        0,
        self_prefixed,
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad path: {}", self)]
struct BareSelfError {
    path: String,
}"#,
        "self",
        0,
        self_prefixed,
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad: {}", Self::LABEL.len())]
struct QualifiedPathRootError {
    path: String,
}"#,
        "Self::LABEL.len()",
        0,
        unsupported,
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad: {}", "prefix".len())]
struct StringLiteralRootError {
    path: String,
}"#,
        r#""prefix".len()"#,
        0,
        unsupported,
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad: {}", if true { "bad" } else { "worse" })]
struct MultiTokenRootError {
    path: String,
}"#,
        r#"if true { "bad" } else { "worse" }"#,
        0,
        unsupported,
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe proc-macro diagnostic formatting test is covered natively; other Miri tests in this target exercise ohno_macros_impl"
)]
fn display_reports_unbalanced_templates_at_the_literal() {
    assert_attribute_diagnostic(
        r#"
#[display("bad path: {path")]
struct UnterminatedPlaceholderError {
    path: String,
}"#,
        r#""bad path: {path""#,
        0,
        "`#[display(...)]` template has a `{` with no matching `}`. \
         Close the placeholder, or write `{{` for a literal brace",
    );
    assert_attribute_diagnostic(
        r#"
#[display("bad path: path}")]
struct UnmatchedClosingBraceError {
    path: String,
}"#,
        r#""bad path: path}""#,
        0,
        "`#[display(...)]` template has a `}` with no matching `{`. \
         Open the placeholder, or write `}}` for a literal brace",
    );
}

#[test]
fn derive_marker_diagnostics_report_the_marker_attribute() {
    assert_derive_diagnostic(
        r"struct MarkerError {
    path: String,
    #[error(nonsense)]
    inner: ohno::OhnoCore,
}",
        "error(nonsense)",
        0,
        "`#[error]` takes no arguments",
    );
    assert_derive_diagnostic(
        r#"struct MarkerError {
    path: String,
    #[error = "nonsense"]
    inner: ohno::OhnoCore,
}"#,
        r#"error = "nonsense""#,
        0,
        "`#[error]` takes no arguments",
    );
    assert_derive_diagnostic(
        r"struct MarkerError {
    path: String,
    #[error(generated)]
    inner: ohno::OhnoCore,
}",
        "error(generated)",
        0,
        "`#[error]` takes no arguments",
    );
}

#[test]
fn derive_reports_duplicate_core_markers_at_the_extra_attribute() {
    assert_derive_diagnostic(
        r"struct TwoMarkedFields {
    #[error]
    first: OhnoCore,
    #[error]
    second: OhnoCore,
}",
        "#[error]",
        1,
        "Multiple fields marked with `#[error]`. Mark only the field holding the OhnoCore",
    );
    assert_derive_diagnostic(
        r"struct TwoMarkedTupleFields(#[error] OhnoCore, #[error] OhnoCore);",
        "#[error]",
        1,
        "Multiple fields marked with `#[error]`. Mark only the field holding the OhnoCore",
    );
    assert_derive_diagnostic(
        r"struct DuplicateMarker {
    #[error]
    #[error]
    inner: OhnoCore,
}",
        "#[error]",
        1,
        "Duplicate `#[error]` on the same field. Mark it once",
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe proc-macro diagnostic formatting test is covered natively; other Miri tests in this target exercise ohno_macros_impl"
)]
fn error_attribute_reports_every_rewrite_incompatibility() {
    assert_attribute_diagnostic(
        r"struct AlreadyMarked {
    path: String,
    #[error]
    inner: ohno::OhnoCore,
}",
        "#[error]",
        0,
        "`#[ohno::error]` adds the OhnoCore field itself and generates the error representation from it, \
         so no field may be marked with `#[error]`. Remove the marker to keep the field as data, or use \
         `#[derive(ohno::Error)]` to place the core explicitly",
    );
    assert_attribute_diagnostic(
        r"
#[no_constructors]
struct NoConstructors {
    path: String,
}",
        "#[no_constructors]",
        0,
        "`#[no_constructors]` is not supported under `#[ohno::error]`. A constructor has to initialize the \
         OhnoCore field, and the field inserted by `#[ohno::error]` is an implementation detail with no \
         stable name or position, so it must not be referred to in code. Use `#[derive(ohno::Error)]` and \
         declare the OhnoCore field explicitly",
    );
    assert_attribute_diagnostic(
        r"struct ReservedMarkerError {
    path: String,
    /// ohno::generated-core@7f3d9c2a
    mine: ohno::OhnoCore,
}",
        "/// ohno::generated-core@7f3d9c2a\n    mine: ohno::OhnoCore",
        0,
        "This doc comment is reserved for `#[ohno::error]`, which puts it on the OhnoCore field it adds. \
         Remove it; if this is the field holding the OhnoCore, use `#[derive(ohno::Error)]` and mark it \
         with `#[error]`",
    );
}
