// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Macros for the [`coseva`](https://docs.rs/coseva) crate.
//!
//! Do not depend on this crate directly. Use the re-exports from
//! [`coseva`](https://docs.rs/coseva) instead.

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

extern crate proc_macro;

use proc_macro::TokenStream;
use syn::{Path, parse_quote};

#[expect(missing_docs, reason = "documented in the coseva re-export")]
#[proc_macro_derive(CsvDecode, attributes(csv))]
pub fn derive_csv_decode(input: TokenStream) -> TokenStream {
    let root_path: Path = parse_quote!(::coseva);
    coseva_macros_impl::derive_csv_decode(input.into(), &root_path).into()
}

#[expect(missing_docs, reason = "documented in the coseva re-export")]
#[proc_macro_derive(CsvEncode, attributes(csv))]
pub fn derive_csv_encode(input: TokenStream) -> TokenStream {
    let root_path: Path = parse_quote!(::coseva);
    coseva_macros_impl::derive_csv_encode(input.into(), &root_path).into()
}
