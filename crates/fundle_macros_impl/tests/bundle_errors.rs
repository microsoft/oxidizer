// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use std::ops::Range;

use proc_macro2::TokenStream;
use syn::{ItemStruct, parse_quote};

mod util;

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
    let tokens = input.parse().unwrap();
    let output = fundle_macros_impl::bundle(TokenStream::new(), tokens).unwrap_or_else(|error| error.to_compile_error());
    let item: syn::ItemMacro = syn::parse2(output).unwrap();
    let ident = item.mac.path.segments.last().unwrap().ident.clone();
    assert_eq!(ident, "compile_error");
    let message: syn::LitStr = syn::parse2(item.mac.tokens).unwrap();
    Diagnostic {
        message: message.value(),
        range: ident.span().byte_range().start..message.span().byte_range().end,
    }
}

#[test]
#[cfg_attr(miri, ignore)]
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
#[cfg_attr(miri, ignore)]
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
