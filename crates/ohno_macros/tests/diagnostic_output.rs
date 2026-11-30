// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-process tests for the diagnostics delegated through the proc-macro shims.

use proc_macro2::{TokenStream, TokenTree};

/// Parses a test input into the token form accepted by the macro implementation.
fn tokens(input: &str) -> TokenStream {
    input.parse().expect("test input must parse as a token stream")
}

/// Expands a direct derive input and returns only its diagnostics.
fn derive_diagnostics(input: &str) -> Vec<String> {
    let output = ohno_macros_impl::derive_error(tokens(input));
    diagnostics(output)
}

/// Runs the attribute rewrite and subsequent derive expansion.
fn attribute_diagnostics(input: &str) -> Vec<String> {
    let expanded = ohno_macros_impl::error(TokenStream::new(), tokens(input));
    let emitted = diagnostics(expanded.clone());
    if !emitted.is_empty() {
        return emitted;
    }

    let output = ohno_macros_impl::derive_error(expanded);
    diagnostics(output)
}

/// Extracts messages from `compile_error!` expansions.
#[expect(clippy::panic, reason = "malformed compile_error output is a test failure in the token parser")]
fn diagnostics(tokens: TokenStream) -> Vec<String> {
    let mut found = Vec::new();
    let mut tokens = tokens.into_iter();

    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Ident(ident) if ident == "compile_error" => {
                assert!(matches!(tokens.next(), Some(TokenTree::Punct(punct)) if punct.as_char() == '!'));
                let Some(TokenTree::Group(group)) = tokens.next() else {
                    panic!("compile_error must contain a token group");
                };
                let message = group.stream();
                assert!(matches!(message.clone().into_iter().next(), Some(TokenTree::Literal(_))));
                found.push(message.to_string());
            }
            TokenTree::Group(group) => found.extend(diagnostics(group.stream())),
            _ => {}
        }
    }

    found
}

/// Builds an expected diagnostic while retaining the source spelling in the test.
fn diagnostic(message: &str) -> String {
    format!("{message:?}")
}

#[test]
fn display_diagnostics_cover_distinct_output_contracts() {
    let cases = [
        (
            r#"
                #[display("bad: {typ}")]
                struct RawIdentifierFieldError {
                    r#type: String,
                }
            "#,
            diagnostic("unknown field `typ` in `#[display(...)]`, available fields: `r#type`"),
        ),
        (
            r#"
                #[display("bad: {}", cnt * 2)]
                struct BinaryRootError {
                    count: u32,
                }
            "#,
            diagnostic("unknown field `cnt` in `#[display(...)]`, available fields: `count`"),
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
            derive_diagnostics(&input),
            [diagnostic("`#[error]` takes no arguments")],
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
        attribute_diagnostics(
            r#"
                #[display("bad path: {1}")]
                struct InjectedIndexError(pub String);
            "#
        ),
        [diagnostic("unknown field `1` in `#[display(...)]`, available fields: `0`")]
    );
}
