// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use fundle_macros_impl_testing::expand_fundle_newtype;
use syn::{ItemStruct, parse_quote};

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn basic_expansion() {
    let item: ItemStruct = parse_quote! {
        #[newtype]
        struct Foo(String);
    };

    insta::assert_snapshot!(expand_fundle_newtype!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn generics_where() {
    let item: ItemStruct = parse_quote! {
        #[newtype]
        struct Foo<T>(T) where T: Clone;
    };

    insta::assert_snapshot!(expand_fundle_newtype!(item));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn generics_inline_bound() {
    let item: ItemStruct = parse_quote! {
        #[newtype]
        struct Foo<T: Clone>(T);
    };

    insta::assert_snapshot!(expand_fundle_newtype!(item));
}
