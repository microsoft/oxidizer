// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Mockall-specific generated wrapper contracts.

use fakeable_impl::fakeable_impl;
use quote::quote;

#[test]
fn mockall_validates_public_mutable_receivers_and_continues_after_gated_errors() {
    let args = quote!(generate_mockall_fake = true);
    let output = fakeable_impl(args.clone(), quote!(impl Service { pub fn update(&mut self, value: u32) {} }));
    let parsed: syn::File = syn::parse2(output).unwrap();
    assert_eq!(parsed.items.len(), 1);
    assert!(
        matches!(&parsed.items[0], syn::Item::Macro(item) if item.mac.path.segments.last().is_some_and(|segment| segment.ident == "compile_error"))
    );

    let output = fakeable_impl(args.clone(), quote!(impl Service { fn private(self) {} pub fn later(&self) {} })).to_string();
    assert!(!output.contains("compile_error"), "{output}");
    let output = fakeable_impl(
        args,
        quote!(impl Service {
            #[cfg(feature = "disabled")]
            pub fn unsupported(self) {}
            pub fn later(&self) {}
        }),
    );
    let parsed: syn::File = syn::parse2(output).unwrap();
    let module = parsed
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Mod(module) if module.ident == "fakes" => Some(module),
            _ => None,
        })
        .unwrap();
    let mock = module
        .content
        .as_ref()
        .unwrap()
        .1
        .iter()
        .find_map(|item| match item {
            syn::Item::Macro(item) if item.mac.path.segments.last().unwrap().ident == "mock" => Some(item),
            _ => None,
        })
        .unwrap();
    assert!(mock.mac.tokens.to_string().contains("fn later"), "{:?}", mock.mac.tokens);
}
