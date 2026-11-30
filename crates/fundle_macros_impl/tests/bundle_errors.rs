// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use proc_macro2::TokenStream;
use quote::quote;
use syn::{ItemStruct, parse_quote};

mod util;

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
    for (input, expected) in [
        (quote! { enum Foo {} }, "expected `struct`"),
        (quote! { struct Foo(u8); }, "fundle::bundle only supports structs with named fields"),
    ] {
        let output = fundle_macros_impl::bundle(TokenStream::new(), input).unwrap_or_else(|error| error.to_compile_error());
        let item: syn::ItemMacro = syn::parse2(output).unwrap();
        assert_eq!(item.mac.path.segments.last().unwrap().ident, "compile_error");
        assert_eq!(syn::parse2::<syn::LitStr>(item.mac.tokens).unwrap().value(), expected);
    }
}
