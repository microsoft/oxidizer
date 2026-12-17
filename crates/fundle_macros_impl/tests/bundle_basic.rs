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
fn basic_expansion() {
    let item: ItemStruct = parse_quote! {
        #[bundle]
        struct Foo {}
    };

    insta::assert_snapshot!(expand_fundle_bundle!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn pub_expansion() {
    let item: ItemStruct = parse_quote! {
        #[bundle]
        pub struct Foo {}
    };

    insta::assert_snapshot!(expand_fundle_bundle!(item));
}
