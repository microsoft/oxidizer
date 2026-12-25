// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use fundle_macros_impl_testing::expand_fundle_bundle;
use syn::{ItemStruct, parse_quote};

// Expansion snapshots intentionally depend on generated implementation details to provide
// broad coverage at a practical test cost. Generated identifiers and formatting are not
// public API guarantees.

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn forward_explicit() {
    let item: ItemStruct = parse_quote! {
        #[bundle]
        struct Foo {
            #[forward(u8, u16)]
            x: Bar,
            #[something_else]
            y: Bar
        }
    };

    insta::assert_snapshot!(expand_fundle_bundle!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn unrelated_attr() {
    let item: ItemStruct = parse_quote! {
        #[bundle]
        struct Foo {
            #[something_else]
            x: Bar
        }
    };

    insta::assert_snapshot!(expand_fundle_bundle!(item));
}
