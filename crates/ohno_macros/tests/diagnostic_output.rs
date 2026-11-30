// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-process tests for the diagnostics delegated through the proc-macro shims.

use std::ops::Range;

use proc_macro2::{TokenStream, TokenTree};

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
fn derive_diagnostics(input: &str) -> Vec<Diagnostic> {
    let output = ohno_macros_impl::derive_error(tokens(input));
    diagnostics(output)
}

/// Runs the attribute rewrite and subsequent derive expansion.
fn attribute_diagnostics(input: &str) -> Vec<Diagnostic> {
    let expanded = ohno_macros_impl::error(TokenStream::new(), tokens(input));
    let emitted = diagnostics(expanded.clone());
    if !emitted.is_empty() {
        return emitted;
    }

    let output = ohno_macros_impl::derive_error(expanded);
    diagnostics(output)
}

/// Extracts messages and source ranges from `compile_error!` expansions.
#[expect(clippy::panic, reason = "malformed compile_error output is a test failure in the token parser")]
fn diagnostics(tokens: TokenStream) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    let mut tokens = tokens.into_iter();

    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Ident(ident) if ident == "compile_error" => {
                assert!(matches!(tokens.next(), Some(TokenTree::Punct(punct)) if punct.as_char() == '!'));
                let Some(TokenTree::Group(group)) = tokens.next() else {
                    panic!("compile_error must contain a token group");
                };
                let Some(TokenTree::Literal(message)) = group.stream().into_iter().next() else {
                    panic!("compile_error must contain a string literal");
                };
                found.push(Diagnostic {
                    message: message.to_string(),
                    range: ident.span().byte_range().start..message.span().byte_range().end,
                });
            }
            TokenTree::Group(group) => found.extend(diagnostics(group.stream())),
            _ => {}
        }
    }

    found
}

/// Builds an expected diagnostic at an occurrence of `range_text`.
#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
fn diagnostic(input: &str, range_text: &str, occurrence: usize, message: &str) -> Diagnostic {
    let start = input.match_indices(range_text).nth(occurrence).map(|(index, _)| index).unwrap();
    Diagnostic {
        message: format!("{message:?}"),
        range: start..start + range_text.len(),
    }
}

#[test]
fn display_reports_unknown_fields_at_their_source_terms() {
    let cases = [
        (
            r#"#[display("bad: {typ}")]
struct RawIdentifierFieldError {
    r#type: String,
}"#,
            r#""bad: {typ}""#,
            "unknown field `typ` in `#[display(...)]`, available fields: `r#type`",
        ),
        (
            r#"#[display("bad path: {pth}")]
struct NamedPlaceholderError {
    path: String,
    code: i32,
}"#,
            r#""bad path: {pth}""#,
            "unknown field `pth` in `#[display(...)]`, available fields: `path`, `code`",
        ),
        (
            r#"#[display("bad: {}", cnt * 2)]
struct BinaryRootError {
    count: u32,
}"#,
            "cnt",
            "unknown field `cnt` in `#[display(...)]`, available fields: `count`",
        ),
        (
            r#"#[display("bad path: {}", pth.display())]
struct PositionalRootError {
    path: String,
    code: i32,
}"#,
            "pth",
            "unknown field `pth` in `#[display(...)]`, available fields: `path`, `code`",
        ),
        (
            r#"#[display("bad path: {1}")]
struct InjectedIndexError(String);"#,
            r#""bad path: {1}""#,
            "unknown field `1` in `#[display(...)]`, available fields: `0`",
        ),
    ];

    for (input, range_text, message) in cases {
        assert_eq!(
            attribute_diagnostics(input),
            [diagnostic(input, range_text, 0, message)],
            "input: {input}"
        );
    }
}

#[test]
fn display_rejects_self_prefixes_and_unsupported_roots_at_the_full_term() {
    let unsupported = "`#[display(...)]` positional arguments are implicitly scoped to `self`, \
         so each argument must be rooted in a field or method of `self`";
    let self_prefixed = "`#[display(...)]` positional arguments are implicitly scoped to `self`, \
         so a field is referenced by its bare name, without a `self.` prefix";
    let cases = [
        (
            r#"#[display("bad path: {}", self.path.display())]
struct PrefixedError {
    path: String,
}"#,
            "self",
            self_prefixed,
        ),
        (
            r#"#[display("bad path: {}", self)]
struct BareSelfError {
    path: String,
}"#,
            "self",
            self_prefixed,
        ),
        (
            r#"#[display("bad: {}", Self::LABEL.len())]
struct QualifiedPathRootError {
    path: String,
}"#,
            "Self::LABEL.len()",
            unsupported,
        ),
        (
            r#"#[display("bad: {}", "prefix".len())]
struct StringLiteralRootError {
    path: String,
}"#,
            r#""prefix".len()"#,
            unsupported,
        ),
        (
            r#"#[display("bad: {}", if true { "bad" } else { "worse" })]
struct MultiTokenRootError {
    path: String,
}"#,
            r#"if true { "bad" } else { "worse" }"#,
            unsupported,
        ),
    ];

    for (input, range_text, message) in cases {
        assert_eq!(
            attribute_diagnostics(input),
            [diagnostic(input, range_text, 0, message)],
            "input: {input}"
        );
    }
}

#[test]
fn display_reports_unbalanced_templates_at_the_literal() {
    let cases = [
        (
            r#"#[display("bad path: {path")]
struct UnterminatedPlaceholderError {
    path: String,
}"#,
            r#""bad path: {path""#,
            "`#[display(...)]` template has a `{` with no matching `}`. \
             Close the placeholder, or write `{{` for a literal brace",
        ),
        (
            r#"#[display("bad path: path}")]
struct UnmatchedClosingBraceError {
    path: String,
}"#,
            r#""bad path: path}""#,
            "`#[display(...)]` template has a `}` with no matching `{`. \
             Open the placeholder, or write `}}` for a literal brace",
        ),
    ];

    for (input, range_text, message) in cases {
        assert_eq!(
            attribute_diagnostics(input),
            [diagnostic(input, range_text, 0, message)],
            "input: {input}"
        );
    }
}

#[test]
fn derive_marker_diagnostics_report_the_marker_attribute() {
    for (marker, range_text) in [
        ("#[error(nonsense)]", "error(nonsense)"),
        (r#"#[error = "nonsense"]"#, r#"error = "nonsense""#),
        ("#[error(generated)]", "error(generated)"),
    ] {
        let input = format!(
            r"
                struct MarkerError {{
                    path: String,
                    {marker}
                    inner: ohno::OhnoCore,
                }}
            "
        );

        assert_eq!(
            derive_diagnostics(&input),
            [diagnostic(&input, range_text, 0, "`#[error]` takes no arguments")],
            "marker: {marker}"
        );
    }
}

#[test]
fn derive_reports_duplicate_core_markers_at_the_extra_attribute() {
    let cases = [
        (
            r"struct TwoMarkedFields {
    #[error]
    first: OhnoCore,
    #[error]
    second: OhnoCore,
}",
            1,
            "Multiple fields marked with `#[error]`. Mark only the field holding the OhnoCore",
        ),
        (
            r"struct TwoMarkedTupleFields(#[error] OhnoCore, #[error] OhnoCore);",
            1,
            "Multiple fields marked with `#[error]`. Mark only the field holding the OhnoCore",
        ),
        (
            r"struct DuplicateMarker {
    #[error]
    #[error]
    inner: OhnoCore,
}",
            1,
            "Duplicate `#[error]` on the same field. Mark it once",
        ),
    ];

    for (input, occurrence, message) in cases {
        assert_eq!(
            derive_diagnostics(input),
            [diagnostic(input, "#[error]", occurrence, message)],
            "input: {input}"
        );
    }
}

#[test]
fn error_attribute_reports_every_rewrite_incompatibility() {
    let cases = [
        (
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
        ),
        (
            r"#[no_constructors]
struct NoConstructors {
    path: String,
}",
            "#[no_constructors]",
            0,
            "`#[no_constructors]` is not supported under `#[ohno::error]`. A constructor has to initialize the \
             OhnoCore field, and the field inserted by `#[ohno::error]` is an implementation detail with no \
             stable name or position, so it must not be referred to in code. Use `#[derive(ohno::Error)]` and \
             declare the OhnoCore field explicitly",
        ),
        (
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
        ),
    ];

    for (input, range_text, occurrence, message) in cases {
        assert_eq!(
            attribute_diagnostics(input),
            [diagnostic(input, range_text, occurrence, message)],
            "input: {input}"
        );
    }
}

#[test]
fn error_attribute_hides_the_injected_tuple_core_from_display() {
    let valid = ohno_macros_impl::error(
        TokenStream::new(),
        tokens(
            r#"
            #[display("bad path: {0}")]
            struct DeclaredIndexError(pub String);
        "#,
        ),
    );
    assert!(!ohno_macros_impl::derive_error(valid).to_string().contains("compile_error"));
}
