// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use proc_macro2::TokenStream as TokenStream2;
#[cfg(test)]
use syn::parse_quote;
use syn::{DeriveInput, Error, Path, parse2};

use crate::decode::expand_decode;
use crate::encode::expand_encode;

/// Expands the `#[derive(CsvDecode)]` macro using `root_path` as the `coseva` crate root.
#[must_use]
pub fn derive_csv_decode(input: TokenStream2, root_path: &Path) -> TokenStream2 {
    parse2::<DeriveInput>(input)
        .and_then(|input| expand_decode(&input, root_path))
        .unwrap_or_else(Error::into_compile_error)
}

/// Expands the `#[derive(CsvEncode)]` macro using `root_path` as the `coseva` crate root.
#[must_use]
pub fn derive_csv_encode(input: TokenStream2, root_path: &Path) -> TokenStream2 {
    parse2::<DeriveInput>(input)
        .and_then(|input| expand_encode(&input, root_path))
        .unwrap_or_else(Error::into_compile_error)
}

/// The default path to the `coseva` crate root used by tests.
#[cfg(test)]
pub(super) fn default_root() -> Path {
    parse_quote!(::coseva)
}
