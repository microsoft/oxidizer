// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-process tests for the derive entrypoint's diagnostics.

use multitude_macros_impl::derive_deserialize_in;
use proc_macro2::TokenStream;
use quote::quote;
use syn::{ItemMacro, LitStr, parse_quote, parse2};

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
fn compile_error_message(output: TokenStream) -> String {
    let item: ItemMacro = parse2(output).unwrap();
    assert_eq!(item.mac.path.segments.last().unwrap().ident, "compile_error");
    parse2::<LitStr>(item.mac.tokens).unwrap().value()
}

#[test]
fn derive_reports_diagnostics() {
    let cases = [
        ("struct Input<'de>(&'de str);", "'de"),
        ("union Input { field: u8 }", "unions"),
        ("#[serde(default)] struct Input(u8);", "default"),
        ("#[serde(default)] struct Input;", "default"),
        ("#[serde(default)] enum Input { Unit }", "default"),
        ("#[serde(transparent)] enum Input { Unit }", "only for structs"),
        ("#[serde(transparent)] struct Input;", "one non-skipped field"),
        ("#[serde(transparent)] struct Input(u8, u16);", "one non-skipped field"),
        ("#[serde(transparent)] struct Input(#[serde(skip)] u8);", "one non-skipped field"),
        ("#[serde(transparent, default)] struct Input { value: u8 }", "default"),
        ("enum Input { #[serde(default)] Unit }", "field-only"),
        ("enum Input { #[multitude(via_serde)] Unit }", "field-only"),
        ("struct Input { #[serde(alias = \"second\")] first: u8, second: u8 }", "second"),
        ("enum Input { #[serde(alias = \"Second\")] First, Second }", "Second"),
        ("struct Input { #[serde(alias = \"first\")] first: u8 }", "first"),
        ("enum Input { #[serde(alias = \"First\")] First }", "First"),
    ];
    for (source, marker) in cases {
        let output = derive_deserialize_in(source.parse().unwrap(), &parse_quote!(::multitude::de));
        assert!(compile_error_message(output).contains(marker), "{source}");
    }
    for name in [
        "__D",
        "__M",
        "__S",
        "__E",
        "__FieldVisitor",
        "__VariantVisitor",
        "__Multitude",
        "__MultitudeUser",
    ] {
        for declaration in [name.to_owned(), format!("const {name}: usize")] {
            let source = format!("struct Input<{declaration}>;");
            let output = derive_deserialize_in(source.parse().unwrap(), &parse_quote!(::multitude::de));
            assert!(compile_error_message(output).contains(name));
        }
    }
}

#[test]
fn derive_propagates_nested_parser_errors() {
    for source in [
        "struct Input { #[serde(default, default)] value: u8 }",
        "enum Input { #[serde(default, default)] Unit }",
        "enum Input { Named { #[serde(default, default)] value: u8 } }",
        "enum Input { #[serde(deserialize_with = \"decode\")] New(#[serde(default, default)] u8) }",
        "#[serde(transparent)] struct Input { #[serde(default, default)] value: u8 }",
    ] {
        let output = derive_deserialize_in(source.parse().unwrap(), &parse_quote!(::multitude::de));
        assert!(compile_error_message(output).contains("duplicate default"));
    }

    let output = derive_deserialize_in(quote! { not a derive input }, &parse_quote!(::multitude::de));
    assert!(!compile_error_message(output).is_empty());
    let output = derive_deserialize_in(
        quote! { #[multitude(crate = "::renamed")] struct Input { value: u8 } },
        &parse_quote!(::wrong::de),
    );
    syn::parse2::<syn::File>(output.clone()).unwrap();
    let output = output.to_string();
    assert!(output.contains(":: renamed :: Arena"));
    assert!(output.contains(":: renamed :: de :: DeserializeIn"));
    assert!(!output.contains("wrong"));
}

#[test]
fn unit_output_matches_snapshot() {
    // The snapshot intentionally depends on generated implementation details so macro
    // expansion changes remain visible without becoming public behavior guarantees.
    let output = derive_deserialize_in(quote! { struct Unit; }, &parse_quote!(::multitude::de));
    let actual = syn::parse2::<syn::File>(output).unwrap();
    insta::assert_snapshot!(prettyplease::unparse(&actual));
}
