// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Macro expansion fixtures for `fundle_macros_impl` integration tests.
//!
//! The exported macros resolve `fundle_macros_impl`, `syn`, `quote`, and
//! `testing` in the invoking test. Expansion at the call site keeps this
//! fixture dependency-free and avoids a reverse dependency on the crate under
//! test.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![expect(missing_docs, reason = "private test utility macros")]

#[macro_export]
macro_rules! expand_fundle_bundle {
    ($item:expr) => {{
        // Extract just the arguments from inside the attribute (empty in this case)
        let attr_args = if let Some(attr) = $item.attrs.iter().find(|a| a.path().is_ident("bundle")) {
            match &attr.meta {
                syn::Meta::Path(_) => quote::quote! {},       // #[bundle] with no args
                syn::Meta::List(list) => list.tokens.clone(), // #[bundle(...)]
                syn::Meta::NameValue(_) => quote::quote! {},  // shouldn't happen for your use case
            }
        } else {
            quote::quote! {}
        };

        // Create a clean item without the bundle attribute
        let mut clean_item = $item.clone();
        clean_item.attrs.retain(|attr| !attr.path().is_ident("bundle"));
        let item_tokens = quote::quote! { #clean_item };

        let output = fundle_macros_impl::bundle(attr_args, item_tokens).unwrap_or_else(|e| e.to_compile_error());

        testing::render_expansion(&output)
    }};
}

#[macro_export]
macro_rules! expand_fundle_deps {
    ($item:expr) => {{
        // Extract just the arguments from inside the attribute (empty in this case)
        let attr_args = if let Some(attr) = $item.attrs.iter().find(|a| a.path().is_ident("deps")) {
            match &attr.meta {
                syn::Meta::Path(_) => quote::quote! {},       // #[deps] with no args
                syn::Meta::List(list) => list.tokens.clone(), // #[deps(...)]
                syn::Meta::NameValue(_) => quote::quote! {},  // shouldn't happen for your use case
            }
        } else {
            quote::quote! {}
        };

        // Create a clean item without the deps attribute
        let mut clean_item = $item.clone();
        clean_item.attrs.retain(|attr| !attr.path().is_ident("deps"));
        let item_tokens = quote::quote! { #clean_item };

        let output = fundle_macros_impl::deps(attr_args, item_tokens).unwrap_or_else(|e| e.to_compile_error());

        testing::render_expansion(&output)
    }};
}

#[macro_export]
macro_rules! expand_fundle_newtype {
    ($item:expr) => {{
        // Extract just the arguments from inside the attribute (empty in this case)
        let attr_args = if let Some(attr) = $item.attrs.iter().find(|a| a.path().is_ident("newtype")) {
            match &attr.meta {
                syn::Meta::Path(_) => quote::quote! {},       // #[newtype] with no args
                syn::Meta::List(list) => list.tokens.clone(), // #[newtype(...)]
                syn::Meta::NameValue(_) => quote::quote! {},  // shouldn't happen for your use case
            }
        } else {
            quote::quote! {}
        };

        // Create a clean item without the newtype attribute
        let mut clean_item = $item.clone();
        clean_item.attrs.retain(|attr| !attr.path().is_ident("newtype"));
        let item_tokens = quote::quote! { #clean_item };

        let output = fundle_macros_impl::newtype(attr_args, item_tokens).unwrap_or_else(|e| e.to_compile_error());

        testing::render_expansion(&output)
    }};
}
