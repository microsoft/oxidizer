// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use proc_macro2::TokenStream;
use syn::File;

pub(crate) fn render_expansion(tokens: &TokenStream) -> String {
    let file: File = syn::parse2(tokens.clone()).expect("expansion must parse as a Rust file");
    prettyplease::unparse(&file)
}
