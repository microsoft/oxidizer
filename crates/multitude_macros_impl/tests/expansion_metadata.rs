// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Error recovery and helper-name uniqueness for multiple custom variants.

use std::collections::HashSet;

use multitude_macros_impl::derive_deserialize_in;
use quote::{ToTokens, quote};
use syn::visit::Visit as _;

#[derive(Default)]
/// Records custom seed implementations and calls in one generated expansion.
struct ExpansionStructure {
    custom_seed_impls: Vec<CustomSeedImplementation>,
}

/// Associates one generated seed type with the decoder calls inside its implementation.
struct CustomSeedImplementation {
    self_type: String,
    calls: Vec<Vec<String>>,
}

/// Collects decoder call paths inside one seed implementation.
#[derive(Default)]
struct CallStructure {
    calls: Vec<Vec<String>>,
}

impl<'ast> syn::visit::Visit<'ast> for CallStructure {
    fn visit_expr_call(&mut self, i: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*i.func
            && path.qself.is_none()
        {
            self.calls
                .push(path.path.segments.iter().map(|segment| segment.ident.to_string()).collect());
        }
        syn::visit::visit_expr_call(self, i);
    }
}

impl<'ast> syn::visit::Visit<'ast> for ExpansionStructure {
    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if i.trait_
            .as_ref()
            .is_some_and(|(path, _)| path.segments.last().is_some_and(|segment| segment.ident == "DeserializeSeed"))
        {
            let mut calls = CallStructure::default();
            calls.visit_item_impl(i);
            self.custom_seed_impls.push(CustomSeedImplementation {
                self_type: i.self_ty.to_token_stream().to_string(),
                calls: calls.calls,
            });
        }
        syn::visit::visit_item_impl(self, i);
    }
}

#[test]
fn missing_attribute_values_are_diagnostics_not_panics() {
    for source in [
        quote!(
            #[multitude(crate)]
            struct Record {
                value: u8,
            }
        ),
        quote!(
            #[serde(expecting)]
            struct Record {
                value: u8,
            }
        ),
        quote!(
            struct Record {
                #[multitude(deserialize_with)]
                value: u8,
            }
        ),
        quote!(
            struct Record {
                #[serde(alias)]
                value: u8,
            }
        ),
        quote!(
            struct Record {
                #[serde(deserialize_with)]
                value: u8,
            }
        ),
        quote!(
            #[serde(transparent)]
            struct Record {
                #[serde(alias)]
                value: u8,
            }
        ),
        quote!(
            enum Record {
                #[serde(deserialize_with)]
                One(u8),
            }
        ),
    ] {
        let output = derive_deserialize_in(source, &syn::parse_quote!(::multitude::de));
        assert!(output.to_string().contains("compile_error"), "{output}");
        assert!(output.to_string().contains("expected `=`"), "{output}");
    }
}

#[test]
fn custom_variant_seeds_are_unique_for_nonzero_indices() {
    let output = derive_deserialize_in(
        quote! {
            enum Record {
                Plain,
                #[serde(deserialize_with = "decode_first")] First(u32),
                #[serde(deserialize_with = "decode_second")] Second { value: u32 },
            }
        },
        &syn::parse_quote!(::multitude::de),
    );
    let parsed: syn::File = syn::parse2(output).unwrap();
    let mut structure = ExpansionStructure::default();
    structure.visit_file(&parsed);
    assert_eq!(
        structure.custom_seed_impls.len(),
        2,
        "each custom payload variant must have one seed definition"
    );
    let mut self_types = structure
        .custom_seed_impls
        .iter()
        .map(|implementation| implementation.self_type.as_str())
        .collect::<HashSet<_>>();
    assert_eq!(self_types.len(), 2, "custom variants must use distinct seed types");
    for deserializer in ["decode_first", "decode_second"] {
        let implementations = structure
            .custom_seed_impls
            .iter()
            .filter(|implementation| implementation.calls.iter().any(|path| path.ends_with(&[deserializer.into()])))
            .collect::<Vec<_>>();
        assert_eq!(implementations.len(), 1, "exactly one seed must invoke {deserializer}");
        assert!(self_types.remove(implementations[0].self_type.as_str()));
    }
}

#[test]
fn generated_deserializer_metadata_includes_aliases_and_excludes_skips() {
    let output = derive_deserialize_in(
        quote! {
            #[serde(deny_unknown_fields)]
            struct Record {
                #[serde(alias = "old")] value: u32,
                #[serde(skip)] hidden: u32,
            }
        },
        &syn::parse_quote!(::multitude::de),
    )
    .to_string();
    assert!(output.contains(&quote!(&["value", "old"]).to_string()), "{output}");
    assert!(
        output.contains(&quote!("value" => ::core::result::Result::Ok).to_string()),
        "{output}"
    );
    assert!(output.contains("unknown_field"));
    let output = derive_deserialize_in(
        quote!(
            enum Record {
                #[serde(alias = "old")]
                One,
                #[serde(skip)]
                Hidden,
                Two {
                    #[serde(alias = "legacy")]
                    value: u32,
                },
            }
        ),
        &syn::parse_quote!(::multitude::de),
    )
    .to_string();
    assert!(output.contains(&quote!(&["One", "old", "Two"]).to_string()), "{output}");
    assert!(output.contains(&quote!(&["value", "legacy"]).to_string()), "{output}");
    assert!(
        output.contains(&quote!("One" => ::core::result::Result::Ok).to_string()),
        "{output}"
    );
}
