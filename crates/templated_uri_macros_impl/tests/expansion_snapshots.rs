// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-memory macro expansion snapshots.
//!
//! These snapshots intentionally pin the implementation details of generated
//! code. They make unexpected token-stream changes visible without exposing
//! those implementation choices through public behavior tests. Fixtures in
//! `tests/snapshots/` are embedded at build time and are never rewritten by
//! tests. After an intentional expansion change, edit the expected output below
//! the YAML front matter and rerun `expansion_snapshots`.

use proc_macro2::TokenStream;
use quote::quote;
use templated_uri_macros_impl::{raw_derive_impl, templated_paq_impl, uri_param_derive_impl};

fn pretty_paq(attr: &TokenStream, item: TokenStream) -> String {
    let output = templated_paq_impl(attr, item);
    prettyplease::unparse(&syn::parse_file(&output.to_string()).expect("macro output must be valid Rust syntax"))
}

fn pretty_raw(input: TokenStream) -> String {
    let output = raw_derive_impl(input);
    prettyplease::unparse(&syn::parse_file(&output.to_string()).expect("macro output must be valid Rust syntax"))
}

fn pretty_uri_param(input: TokenStream) -> String {
    let output = uri_param_derive_impl(input);
    prettyplease::unparse(&syn::parse_file(&output.to_string()).expect("macro output must be valid Rust syntax"))
}

fn assert_snapshot(name: &str, expected: &str, actual: &str) {
    let expected = expected.replace("\r\n", "\n");
    let expected = expected
        .split_once("---\n")
        .expect("snapshot starts with YAML frontmatter")
        .1
        .split_once("---\n")
        .expect("snapshot frontmatter ends before the expected output")
        .1;
    let actual = actual.replace("\r\n", "\n");
    if actual != expected {
        for (index, (expected_line, actual_line)) in expected.lines().zip(actual.lines()).enumerate() {
            assert_eq!(actual_line, expected_line, "snapshot {name} differs at line {}", index + 1);
        }

        let expected_lines = expected.lines().count();
        let actual_lines = actual.lines().count();
        assert_eq!(
            actual_lines, expected_lines,
            "snapshot {name} line count differs (expected {expected_lines}, actual {actual_lines})"
        );
        assert_eq!(actual, expected, "snapshot {name} differs");
    }
}

macro_rules! assert_paq_snapshot {
    ($name:literal, $attr:tt, $item:item $(,)?) => {{
        let output_pretty = pretty_paq(&quote!$attr, quote! { $item });
        assert_snapshot(
            $name,
            include_str!(concat!("snapshots/expansion_snapshots__", $name, ".snap")),
            &output_pretty,
        );
    }};
}

macro_rules! assert_raw_snapshot {
    ($name:literal, $item:item $(,)?) => {{
        let output_pretty = pretty_raw(quote! { $item });
        assert_snapshot(
            $name,
            include_str!(concat!("snapshots/expansion_snapshots__", $name, ".snap")),
            &output_pretty,
        );
    }};
}

macro_rules! assert_uri_param_snapshot {
    ($name:literal, $item:item $(,)?) => {{
        let output_pretty = pretty_uri_param(quote! { $item });
        assert_snapshot(
            $name,
            include_str!(concat!("snapshots/expansion_snapshots__", $name, ".snap")),
            &output_pretty,
        );
    }};
}

#[test]
fn test_templated_uri_impl() {
    assert_paq_snapshot!(
        "templated_uri_impl",
        [template = "/example.com/{param}/{+param2}{/param3,param4}"],
        struct Test {
            param: String,
            param2: EscapedString,
            param3: String,
            param4: String,
        }
    );
}

#[test]
fn test_templated_unredacted_uri_impl() {
    assert_paq_snapshot!(
        "templated_unredacted_uri_impl",
        [template = "/example.com/{param}/{+param2}{/param3,param4}", unredacted],
        struct Test {
            param: String,
            param2: EscapedString,
            param3: String,
            param4: String,
        }
    );
}

#[test]
fn test_field_level_unredacted() {
    assert_paq_snapshot!(
        "field_level_unredacted",
        [template = "/example.com/{param}/{+param2}{/param3,param4}"],
        struct Test {
            param: String,
            #[templated(unredacted)]
            param2: EscapedString,
            param3: String,
            param4: String,
        }
    );
}

#[test]
fn test_query_param_is_kv_expansion() {
    assert_paq_snapshot!(
        "query_param_is_kv_expansion",
        [template = "/api/{resource}{?page,limit}"],
        struct QueryTest {
            resource: String,
            page: String,
            limit: String,
        }
    );
}

#[test]
fn test_optional_field_codegen() {
    assert_paq_snapshot!(
        "optional_field_codegen",
        [template = "/items/{id}{?filter,limit}"],
        struct OptionalTest {
            id: u32,
            filter: String,
            limit: Option<u32>,
        }
    );
}

#[test]
fn test_optional_field_with_unredacted_codegen() {
    assert_paq_snapshot!(
        "optional_field_with_unredacted_codegen",
        [template = "/items{?filter,limit}"],
        struct OptionalUnredactedTest {
            #[unredacted]
            filter: String,
            #[unredacted]
            limit: Option<u32>,
        }
    );
}

#[test]
fn test_optional_reference_field_codegen() {
    assert_paq_snapshot!(
        "optional_reference_field_codegen",
        [template = "/items{?name}"],
        struct ReferenceOptional {
            name: Option<&'static str>,
        }
    );
}

#[test]
fn test_insufficient_template_impl() {
    assert_paq_snapshot!(
        "insufficient_template_impl",
        [template = "/{param}/{param2}"],
        struct InsufficientTemplate {
            param: String,
        }
    );
}

#[test]
fn test_enum_struct_item_error() {
    assert_paq_snapshot!(
        "enum_struct_item_error",
        [],
        enum TestEnum {
            Variant1 { param: String },
        }
    );
}

#[test]
fn test_enum_single_item_only_error() {
    assert_paq_snapshot!(
        "enum_single_item_only_error",
        [],
        enum TestEnum {
            Variant1(String, String),
        }
    );
}

#[test]
fn test_template_enum_impl() {
    assert_paq_snapshot!(
        "template_enum_impl",
        [],
        enum Test {
            FirstTemplate(First),
            SecondTemplate(Second),
        }
    );
}

#[test]
fn test_raw_impl() {
    assert_raw_snapshot!("raw_impl", struct MyFragment(String););
}

#[test]
fn test_raw_with_custom_type() {
    assert_raw_snapshot!("raw_with_custom_type", struct CustomFragment(EscapedString););
}

#[test]
fn test_raw_named_fields_error() {
    assert_raw_snapshot!(
        "raw_named_fields_error",
        struct InvalidFragment {
            value: String,
        }
    );
}

#[test]
fn test_raw_multiple_fields_error() {
    assert_raw_snapshot!("raw_multiple_fields_error", struct TooManyFields(String, String););
}

#[test]
fn test_raw_enum_error() {
    assert_raw_snapshot!(
        "raw_enum_error",
        enum FragmentEnum {
            Variant(String),
        }
    );
}

#[test]
fn test_raw_union_error() {
    assert_raw_snapshot!("raw_union_error", union UnsafeFragmentUnion { value: u32, });
}

#[test]
fn test_uri_param_impl() {
    assert_uri_param_snapshot!("uri_param_impl", struct SafeFragment(String););
}

#[test]
fn test_uri_param_named_fields_error() {
    assert_uri_param_snapshot!(
        "uri_param_named_fields_error",
        struct InvalidSafeFragment {
            value: String,
        }
    );
}

#[test]
fn test_uri_param_enum_error() {
    assert_uri_param_snapshot!(
        "uri_param_enum_error",
        enum SafeFragmentEnum {
            Variant(String),
        }
    );
}

#[test]
fn test_uri_param_union_error() {
    assert_uri_param_snapshot!("uri_param_union_error", union SafeFragmentUnion { value: u32, });
}

#[test]
fn test_uri_param_multiple_fields_error() {
    assert_uri_param_snapshot!("uri_param_multiple_fields_error", struct TooManySafeFields(String, String););
}

#[test]
fn test_uri_param_zero_fields_error() {
    assert_uri_param_snapshot!("uri_param_zero_fields_error", struct NoFields(););
}

#[test]
fn test_union_not_supported_error() {
    assert_paq_snapshot!(
        "union_not_supported_error",
        [template = "/{param}"],
        union TestUnion {
            field1: u32,
            field2: i32,
        }
    );
}

#[test]
fn test_generic_struct_rejected() {
    assert_paq_snapshot!(
        "generic_struct_rejected",
        [template = "/{param}"],
        struct GenericTemplate<T> {
            param: T,
        }
    );
}
