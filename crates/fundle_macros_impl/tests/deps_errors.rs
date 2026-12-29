// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use fundle_macros_impl_testing::expand_fundle_deps;
use syn::{ItemStruct, ItemUnion, parse_quote};

#[test]
#[cfg_attr(miri, ignore)]
fn empty() {
    let item: ItemStruct = parse_quote! {
        #[deps]
        struct Foo {}
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}

#[test]
#[cfg_attr(miri, ignore)]
fn tuple() {
    let item: ItemStruct = parse_quote! {
        #[deps]
        struct Foo(u8);
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}

#[test]
#[cfg_attr(miri, ignore)]
fn unit() {
    let item: ItemStruct = parse_quote! {
        #[deps]
        struct Foo;
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}

#[test]
#[cfg_attr(miri, ignore)]
fn union() {
    let item: ItemUnion = parse_quote! {
        #[deps]
        union Foo {}
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}
