// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use fundle_macros_impl_testing::expand_fundle_deps;
use syn::{ItemStruct, ItemUnion, parse_quote};

// Expansion and diagnostic snapshots intentionally depend on generated implementation
// details to provide broad coverage at a practical test cost. Generated identifiers and
// formatting are not public API guarantees.

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn empty() {
    let item: ItemStruct = parse_quote! {
        #[deps]
        struct Foo {}
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn tuple() {
    let item: ItemStruct = parse_quote! {
        #[deps]
        struct Foo(u8);
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn unit() {
    let item: ItemStruct = parse_quote! {
        #[deps]
        struct Foo;
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn union() {
    let item: ItemUnion = parse_quote! {
        #[deps]
        union Foo {}
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}
