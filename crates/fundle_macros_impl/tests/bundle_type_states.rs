// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-process bundle type-state contracts.

use fundle_macros_impl::bundle;
use quote::quote;
use testing::render_expansion;

#[test]
fn as_ref_requires_only_the_selected_field_set() {
    let output = bundle(
        quote!(),
        quote!(
            struct Example {
                a: u32,
                b: String,
                c: bool,
            }
        ),
    )
    .unwrap();
    // The snapshot covers generic state preservation through builder and selection
    // operations as well as `AsRef` bounds. Generic parameter names and formatting are
    // implementation details, not public API guarantees.
    insta::assert_snapshot!(render_expansion(&output));
}

#[test]
fn bundle_rejects_malformed_struct_input() {
    for input in [
        quote!(),
        quote!(struct),
        quote!(
            enum Example {}
        ),
    ] {
        bundle(quote!(), input).unwrap_err();
    }
}
