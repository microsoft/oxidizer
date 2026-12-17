// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Test code")]

use data_privacy_macros_impl::classified::classified;
use insta::assert_snapshot;
use quote::quote;
use testing::render_expansion;

// Expansion and diagnostic snapshots intentionally depend on generated implementation
// details to provide broad coverage at a practical test cost. Generated identifiers and
// formatting are not public API guarantees.

#[test]
fn test_classified_impl_empty_args() {
    let attr_args = quote! {};
    let input = quote! {
        pub struct EmailAddress(String);
    };

    let result = classified(attr_args, input);

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.to_string()
            .contains("classified attribute requires a taxonomy and data class name")
    );
}

#[test]
fn test_classified_impl_random_args() {
    let attr_args = quote! {Foo::Bar Baz};
    let input = quote! {
        struct EmailAddress(String);
    };

    let result = classified(attr_args, input);

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("unexpected token"));
}

#[test]
fn test_classified_impl_too_many_named_fields() {
    let attr_args = quote! { ExampleTaxonomy::PersonallyIdentifiableInformation };
    let input = quote! {
        struct EmailAddress { x: String, y: i32 }
    };

    let result = classified(attr_args, input);

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("Struct must have exactly one field"));
}

#[test]
fn test_classified_impl_no_fields() {
    let attr_args = quote! { ExampleTaxonomy::PersonallyIdentifiableInformation };
    let input = quote! {
        struct EmailAddress;
    };

    let result = classified(attr_args, input);

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("Unit structs aren't supported"));
}

#[test]
fn test_classified_impl_too_many_fields() {
    let attr_args = quote! { ExampleTaxonomy::PersonallyIdentifiableInformation };
    let input = quote! {
        struct EmailAddress(String, i32);
    };

    let result = classified(attr_args, input);

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("Tuple struct must have exactly one field"));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn test_success() {
    let attr_args = quote! { ExampleTaxonomy::PersonallyIdentifiableInformation };
    let input = quote! {
        struct EmailAddress(String);
    };

    let result = classified(attr_args, input);
    let pretty = render_expansion(&result.unwrap());

    assert_snapshot!(pretty);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta reads snapshot files from disk, which Miri isolation blocks; native and cargo careful runs verify macro expansion"
)]
fn test_success_named_field() {
    let attr_args = quote! { ExampleTaxonomy::PersonallyIdentifiableInformation };
    let input = quote! {
        struct Token { value: String }
    };

    let result = classified(attr_args, input);
    let pretty = render_expansion(&result.unwrap());

    assert_snapshot!(pretty);
}
