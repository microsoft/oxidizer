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

/// Builds an expected diagnostic while retaining the source spelling in the test.
#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
fn diagnostic(input: &str, range_text: &str, message: &str) -> Diagnostic {
    let start = input.find(range_text).unwrap();
    Diagnostic {
        message: format!("{message:?}"),
        range: start..start + range_text.len(),
    }
}

/// Returns only the messages when a test does not contract on location.
fn messages(diagnostics: Vec<Diagnostic>) -> Vec<String> {
    diagnostics.into_iter().map(|diagnostic| diagnostic.message).collect()
}

#[test]
fn display_diagnostics_cover_message_and_span_contracts() {
    let template_input = r#"#[display("bad: {typ}")]
struct RawIdentifierFieldError {
    r#type: String,
}"#;
    let argument_input = r#"#[display("bad: {}", cnt * 2)]
struct BinaryRootError {
    count: u32,
}"#;
    let multi_token_input = r#"#[display("bad: {}", if true { "bad" } else { "worse" })]
struct MultiTokenArgumentError {
    count: u32,
}"#;

    let cases = [
        (
            template_input,
            diagnostic(
                template_input,
                r#""bad: {typ}""#,
                "unknown field `typ` in `#[display(...)]`, available fields: `r#type`",
            ),
        ),
        (
            argument_input,
            diagnostic(
                argument_input,
                "cnt",
                "unknown field `cnt` in `#[display(...)]`, available fields: `count`",
            ),
        ),
        (
            multi_token_input,
            diagnostic(
                multi_token_input,
                r#"if true { "bad" } else { "worse" }"#,
                "`#[display(...)]` positional arguments are implicitly scoped to `self`, \
                 so each argument must be rooted in a field or method of `self`",
            ),
        ),
    ];

    for (input, expected) in cases {
        assert_eq!(attribute_diagnostics(input), [expected], "input: {input}");
    }
}

#[test]
fn derive_marker_diagnostics_report_the_marker_attribute() {
    for marker in ["#[error(nonsense)]", r#"#[error = "nonsense"]"#, "#[error(generated)]"] {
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
            messages(derive_diagnostics(&input)),
            [format!("{:?}", "`#[error]` takes no arguments")],
            "marker: {marker}"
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

    assert_eq!(
        messages(attribute_diagnostics(
            r#"#[display("bad path: {1}")]
struct InjectedIndexError(pub String);"#
        )),
        [format!("{:?}", "unknown field `1` in `#[display(...)]`, available fields: `0`")]
    );
}
