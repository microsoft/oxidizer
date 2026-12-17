// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use std::ops::Range;

use fundle_macros_impl::bundle;
use fundle_macros_impl_testing::expand_fundle_bundle;
use proc_macro2::TokenStream;
use syn::{ItemMacro, ItemStruct, LitStr, parse_quote, parse2};

// Expansion and diagnostic snapshots intentionally depend on generated implementation
// details to provide broad coverage at a practical test cost. Generated identifiers and
// formatting are not public API guarantees.

/// A macro-owned diagnostic and the source range that it marks.
#[derive(Debug, Eq, PartialEq)]
struct Diagnostic {
    /// The literal text emitted by `compile_error!`.
    message: String,
    /// The byte range covered by the diagnostic span.
    range: Range<usize>,
}

/// Expands one invalid input and returns its message and source range.
#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
fn diagnostic(input: &str) -> Diagnostic {
    let input = input.parse().unwrap();
    let output = bundle(TokenStream::new(), input).unwrap_or_else(|error| error.to_compile_error());
    let output: ItemMacro = parse2(output).unwrap();
    let ident = output.mac.path.segments.last().unwrap().ident.clone();
    assert_eq!(ident, "compile_error");
    let message: LitStr = parse2(output.mac.tokens).unwrap();

    // Syn stores the source start on the macro name and the source end on the
    // generated literal, so both spans are needed for a multi-token item.
    // https://docs.rs/syn/3.0.9/src/syn/error.rs.html#360-406
    Diagnostic {
        message: message.value(),
        range: ident.span().byte_range().start..message.span().byte_range().end,
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn forward_empty() {
    let item: ItemStruct = parse_quote! {
        #[bundle]
        struct Foo {
            #[forward()]
            x: Bar
        }
    };

    insta::assert_snapshot!(expand_fundle_bundle!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn forward_invalid_syntax() {
    let item: ItemStruct = parse_quote! {
        #[bundle]
        struct Foo {
            #[forward(123)]
            x: Bar
        }
    };

    insta::assert_snapshot!(expand_fundle_bundle!(item));
}

#[test]
fn enum_and_tuple_inputs_report_the_supported_input_shape() {
    assert_eq!(
        diagnostic("enum Foo {}"),
        Diagnostic {
            message: String::from("expected `struct`"),
            range: 0..4,
        }
    );
    assert_eq!(
        diagnostic("struct Foo(u8);"),
        Diagnostic {
            message: String::from("fundle::bundle only supports structs with named fields"),
            range: 0..15,
        }
    );
}
