// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event parser contracts.

use observed_macros_impl::{derive_enrichment, event};
use quote::quote;
use syn::visit::Visit as _;

#[derive(Default)]
/// Records function paths called by a generated expansion.
struct CallPaths(Vec<Vec<String>>);

impl<'ast> syn::visit::Visit<'ast> for CallPaths {
    fn visit_expr_call(&mut self, i: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*i.func
            && path.qself.is_none()
        {
            self.0
                .push(path.path.segments.iter().map(|segment| segment.ident.to_string()).collect());
        }
        syn::visit::visit_expr_call(self, i);
    }
}

#[test]
fn optional_borrowed_enrichment_copies_the_pointee() {
    let output = derive_enrichment(quote!(
        struct Optional<'a> {
            #[unredacted]
            #[if_none(drop)]
            value: Option<&'a str>,
        }
    ))
    .unwrap();
    let parsed: syn::File = syn::parse2(output).unwrap();
    let mut calls = CallPaths::default();
    calls.visit_file(&parsed);
    assert!(
        calls.0.iter().any(|path| path.ends_with(&["Arc".into(), "from".into()])),
        "the optional borrowed enrichment value must be copied into owned storage"
    );
}

#[test]
fn named_options_require_string_values() {
    for attr in [
        quote!(#[info(name = 42)]),
        quote!(#[counter(name = 42)]),
        quote!(#[counter(unit = 42)]),
        quote!(#[counter(desc = 42)]),
    ] {
        let error = event(quote!("sample"), quote!(#attr struct Sample {})).unwrap_err();
        assert_eq!(error.to_string(), "expected string literal");
    }
    let error = derive_enrichment(quote!(
        struct Sample {
            #[dimension(metric = 42)]
            value: u32,
        }
    ))
    .unwrap_err();
    assert_eq!(error.to_string(), "expected string literal");
}

#[test]
fn bare_counter_has_no_explicit_description_or_unit() {
    let bare = event(
        quote!("sample"),
        quote!(
            #[counter]
            struct Sample {}
        ),
    )
    .unwrap();
    let explicit = event(
        quote!("sample"),
        quote!(
            #[counter()]
            struct Sample {}
        ),
    )
    .unwrap();
    assert_eq!(bare.to_string(), explicit.to_string());
}
