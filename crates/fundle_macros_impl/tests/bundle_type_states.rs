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
    syn::parse2::<syn::File>(output.clone()).unwrap();
    // The snapshot intentionally covers generated generic state wiring. Generic parameter
    // names and formatting are implementation details, not public API guarantees.
    insta::assert_snapshot!(render_expansion(&output));
}

#[test]
fn builder_and_selection_preserve_other_type_states() {
    let output = bundle(
        quote!(),
        quote!(
            struct Example {
                a: u32,
                b: String,
            }
        ),
    )
    .unwrap();
    syn::parse2::<syn::File>(output.clone()).unwrap();
    // The snapshot intentionally covers how unselected type states flow through the
    // generated builder. Generic parameter names are implementation details.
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
