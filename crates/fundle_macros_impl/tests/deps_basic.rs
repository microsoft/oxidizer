// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use fundle_macros_impl_testing::expand_fundle_deps;
use syn::{ItemStruct, parse_quote};

#[test]
#[cfg_attr(miri, ignore)]
fn basic_expansion() {
    let item: ItemStruct = parse_quote! {
        #[deps]
        struct Foo {
            x: String
        }
    };

    insta::assert_snapshot!(expand_fundle_deps!(item));
}
