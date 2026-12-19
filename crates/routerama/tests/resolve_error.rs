// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Capture-related `ResolveError` accessors and formatting, plus an encoding
//! error surfacing from a live resolve.

#![allow(
    clippy::literal_string_with_formatting_args,
    reason = "route path templates use `{var}` capture syntax, not string formatting"
)]

use routerama::{ResolveError, resolver};

#[test]
fn field_returns_the_offending_field_for_every_variant() {
    assert_eq!(ResolveError::MissingCapture("a").field(), Some("a"));
    assert_eq!(ResolveError::InvalidCapture("b").field(), Some("b"));
    assert_eq!(ResolveError::UndecodableCapture("c").field(), Some("c"));
}

#[test]
fn display_renders_each_variant() {
    assert_eq!(
        ResolveError::InvalidPath("/books?sort=title").to_string(),
        "expected a URI path without a query or fragment, got `/books` (query or fragment omitted)"
    );
    assert_eq!(
        ResolveError::InvalidPath("/books").to_string(),
        "expected a URI path without a query or fragment, got `/books`"
    );
    assert_eq!(ResolveError::MissingCapture("a").to_string(), "missing capture for field `a`");
    assert_eq!(
        ResolveError::InvalidCapture("b").to_string(),
        "failed to parse capture for field `b`"
    );
    assert_eq!(
        ResolveError::UndecodableCapture("c").to_string(),
        "failed to percent-decode capture for field `c`"
    );
}

#[test]
fn display_escapes_control_characters_and_omits_query_and_fragment_values() {
    let invalid_query = ResolveError::InvalidPath("/books/\x1b[31mred\r\n?token=topsecret#secret-anchor");
    let rendered_query = invalid_query.to_string();
    assert_eq!(invalid_query.path(), Some("/books/\x1b[31mred\r\n?token=topsecret#secret-anchor"));
    assert!(!rendered_query.contains("topsecret"));
    assert!(!rendered_query.contains("secret-anchor"));
    assert!(!rendered_query.chars().any(char::is_control));
    assert_eq!(
        rendered_query,
        r"expected a URI path without a query or fragment, got `/books/\u{1b}[31mred\r\n` (query or fragment omitted)"
    );

    let invalid_fragment = ResolveError::InvalidPath("/books#private-anchor");
    let rendered_fragment = invalid_fragment.to_string();
    assert_eq!(invalid_fragment.path(), Some("/books#private-anchor"));
    assert!(!rendered_fragment.contains("private-anchor"));
    assert_eq!(
        rendered_fragment,
        "expected a URI path without a query or fragment, got `/books` (query or fragment omitted)"
    );

    let not_found = ResolveError::NotFound("/a\r\nforged\x1b[31m\0/end");
    let rendered_not_found = not_found.to_string();
    assert_eq!(not_found.path(), Some("/a\r\nforged\x1b[31m\0/end"));
    assert!(!rendered_not_found.chars().any(char::is_control));
    assert_eq!(rendered_not_found, r"no route matched path `/a\r\nforged\u{1b}[31m\0/end`");

    // Non-control punctuation such as quotes and backslashes must pass through verbatim
    // rather than being passed to `char::escape_debug`.
    assert_eq!(
        ResolveError::NotFound(r#"/a'b"c\d"#).to_string(),
        r#"no route matched path `/a'b"c\d`"#
    );
}

#[test]
fn display_propagates_formatter_write_errors() {
    use core::fmt::{self, Write as _};

    struct BudgetWriter {
        output: String,
        remaining_bytes: usize,
    }

    impl fmt::Write for BudgetWriter {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            if s.len() > self.remaining_bytes {
                return Err(fmt::Error);
            }
            self.remaining_bytes -= s.len();
            self.output.push_str(s);
            Ok(())
        }
    }

    let long_path = format!("/{}", "a".repeat(300));
    let cases = [
        ResolveError::InvalidPath("/a\nb?q=1"),
        ResolveError::InvalidPath("/plain"),
        ResolveError::NotFound(&long_path),
    ];
    for error in cases {
        let rendered = error.to_string();
        for budget in 0..rendered.len() {
            let mut writer = BudgetWriter {
                output: String::new(),
                remaining_bytes: budget,
            };
            assert!(
                write!(writer, "{error}").is_err(),
                "expected write failure at byte budget {budget} for `{error}`"
            );
        }
        let mut exact = BudgetWriter {
            output: String::new(),
            remaining_bytes: rendered.len(),
        };
        write!(exact, "{error}").unwrap();
        assert_eq!(exact.output, rendered);
    }
}

#[test]
fn display_truncates_long_paths_on_utf8_boundaries() {
    let exact = format!("/{}", "a".repeat(255));
    assert_eq!(exact.len(), 256);
    assert_eq!(
        ResolveError::NotFound(&exact).to_string(),
        format!("no route matched path `{exact}`")
    );

    let long_invalid = format!("/{}?secret=value", "a".repeat(1024));
    let rendered_invalid = ResolveError::InvalidPath(&long_invalid).to_string();
    assert_eq!(
        rendered_invalid,
        format!(
            "expected a URI path without a query or fragment, got `/{}... (truncated)` (query or fragment omitted)",
            "a".repeat(255)
        )
    );
    assert!(!rendered_invalid.contains("secret"));

    // 255 ASCII bytes + a 4-byte character straddles the 256-byte cap.
    let multibyte = format!("/{}{}", "b".repeat(254), "🦀".repeat(4));
    let rendered_multibyte = ResolveError::NotFound(&multibyte).to_string();
    assert_eq!(
        rendered_multibyte,
        format!("no route matched path `/{}... (truncated)`", "b".repeat(254))
    );

    // Control characters before the cap count their escaped byte length toward the 256-byte preview budget.
    let controlled = format!("/\n{}", "c".repeat(300));
    let rendered_controlled = ResolveError::NotFound(&controlled).to_string();
    assert_eq!(
        rendered_controlled,
        format!(r"no route matched path `/\n{}... (truncated)`", "c".repeat(253))
    );

    // Control-heavy input cannot expand past the 256-byte preview budget, and truncation
    // happens before the next escaped character rather than splitting an escape sequence.
    let control_flood = format!("/{}", "\x1b".repeat(100));
    let rendered_flood = ResolveError::NotFound(&control_flood).to_string();
    assert_eq!(
        rendered_flood,
        format!("no route matched path `/{}... (truncated)`", r"\u{1b}".repeat(42))
    );

    // Boundary where a 2-byte escape fits at 256 rendered bytes vs overflows at 257.
    let exact_escape = format!("{}\n", "a".repeat(254));
    assert_eq!(
        ResolveError::NotFound(&exact_escape).to_string(),
        format!(r"no route matched path `{}\n`", "a".repeat(254))
    );
    let overflow_escape = format!("{}\n", "a".repeat(255));
    assert_eq!(
        ResolveError::NotFound(&overflow_escape).to_string(),
        format!("no route matched path `{}... (truncated)`", "a".repeat(255))
    );

    // Multi-byte C1 control characters advance past their full UTF-8 byte length.
    assert_eq!(
        ResolveError::NotFound("/a\u{85}b").to_string(),
        r"no route matched path `/a\u{85}b`"
    );
}

#[resolver]
#[derive(Debug)]
enum Route {
    #[route(GET, "/books/{book}")]
    GetBook { book: String },
}

#[test]
fn a_malformed_escape_resolves_to_a_decode_error() {
    let resolver = Route::resolver();
    assert!(matches!(
        resolver.resolve("GET", "/books/%2"),
        Err(ResolveError::UndecodableCapture("book"))
    ));
}

#[test]
fn a_well_formed_capture_decodes_successfully() {
    let resolver = Route::resolver();
    match resolver.resolve("GET", "/books/a%20b") {
        Ok(Route::GetBook { book }) => assert_eq!(book, "a b"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn resolve_error_accessors_display_and_source_are_consistent() {
    use std::error::Error as _;

    let not_found = ResolveError::NotFound("/missing");
    assert_eq!(not_found.path(), Some("/missing"));
    assert_eq!(not_found.field(), None);
    assert_eq!(not_found.to_string(), "no route matched path `/missing`");
    assert!(not_found.source().is_none());

    let invalid_path = ResolveError::InvalidPath("/books#reviews");
    assert_eq!(invalid_path.path(), Some("/books#reviews"));
    assert_eq!(invalid_path.field(), None);
    assert!(invalid_path.source().is_none());

    let capture = ResolveError::InvalidCapture("book");
    assert_eq!(capture.path(), None);
    assert_eq!(capture.field(), Some("book"));
    assert_eq!(capture.to_string(), "failed to parse capture for field `book`");
    assert!(capture.source().is_none());
}
