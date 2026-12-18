// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Complete expansion and diagnostic snapshots for the public derive entry points.

mod support;

use std::fmt::Write;
use std::fs;
use std::ops::Range;
use std::path::Path;

use coseva_macros_impl::{derive_csv_decode, derive_csv_encode};
use proc_macro2::TokenStream;
use quote::quote;
use support::render_expansion;
use syn::punctuated::Punctuated;
use syn::{DeriveInput, File, Item, LitStr, Token, parse_quote};

#[expect(clippy::panic, reason = "unexpected output must fail the diagnostic test")]
fn diagnostics(tokens: TokenStream) -> Vec<(String, Range<usize>)> {
    let file: File = syn::parse2(tokens).expect("diagnostics must parse as a Rust file");
    assert!(!file.items.is_empty(), "a rejection must emit a diagnostic");
    file.items
        .into_iter()
        .map(|item| {
            let Item::Macro(item) = item else {
                panic!("a rejected input must emit only compile_error! invocations");
            };
            assert_eq!(item.mac.path.segments.last().expect("macro has a name").ident, "compile_error");
            let message: LitStr = syn::parse2(item.mac.tokens).expect("compile_error! must contain a message");
            (message.value(), message.span().byte_range())
        })
        .collect()
}

#[test]
fn the_entry_points_honor_the_supplied_crate_root() {
    let input = quote! { struct Row { a: u32 } };
    let root = parse_quote!(::renamed);
    insta::assert_snapshot!("renamed_decode", render_expansion(&derive_csv_decode(input.clone(), &root)));
    insta::assert_snapshot!("renamed_encode", render_expansion(&derive_csv_encode(input, &root)));
}

#[test]
fn malformed_inputs_emit_complete_diagnostics() {
    for (name, source) in [
        ("invalid_tokens", "this is not a struct"),
        ("empty_input", ""),
        ("incomplete_struct", "struct"),
    ] {
        let input: TokenStream = source.parse().expect("input tokenizes");
        let root = parse_quote!(::coseva);
        for (derive, output) in [
            ("decode", derive_csv_decode(input.clone(), &root)),
            ("encode", derive_csv_encode(input, &root)),
        ] {
            let _ = diagnostics(output.clone());
            insta::assert_snapshot!(format!("{name}_{derive}"), render_expansion(&output));
        }
    }
}

#[test]
fn rejected_inputs_snapshot_the_entire_error_and_its_source() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inputs");
    let mut paths: Vec<_> = fs::read_dir(directory)
        .expect("diagnostic input directory exists")
        .map(|entry| entry.expect("input is readable").path())
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "diagnostic input directory must not be empty");
    for path in paths {
        let source = fs::read_to_string(&path).expect("input is readable");
        let file = syn::parse_file(&source).expect("input has valid Rust syntax");
        let mut expansions = String::new();
        let mut derives = 0;
        for item in file.items {
            let (Item::Struct(_) | Item::Enum(_) | Item::Union(_)) = item else {
                continue;
            };
            let input: DeriveInput = syn::parse2(quote!(#item)).expect("derive input");
            for attribute in &input.attrs {
                if attribute.path().is_ident("derive") {
                    let names = attribute
                        .parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
                        .expect("derive names");
                    for name in names {
                        let root = parse_quote!(::coseva);
                        let output = if name.is_ident("CsvDecode") {
                            derive_csv_decode(quote!(#input), &root)
                        } else {
                            assert!(name.is_ident("CsvEncode"), "unexpected derive in {path:?}");
                            derive_csv_encode(quote!(#input), &root)
                        };
                        writeln!(expansions, "{}", render_expansion(&output)).unwrap();
                        for (message, range) in diagnostics(output) {
                            let excerpt = &source[range.clone()];
                            writeln!(expansions, "{message}\nsource {range:?}: {excerpt:?}").unwrap();
                        }
                        derives += 1;
                    }
                }
            }
        }
        assert!(derives > 0, "input has no derive: {path:?}");
        let name = path.file_stem().unwrap().to_str().unwrap();
        insta::with_settings!({ description => source, omit_expression => true }, {
            insta::assert_snapshot!(name, expansions);
        });
    }
}

#[test]
#[should_panic(expected = "expansion must parse as a Rust file")]
fn malformed_expansions_cannot_be_accepted_as_snapshots() {
    render_expansion(&quote!(1 + 1));
}

#[test]
fn skip_conflict_points_to_the_first_alias() {
    let source = "struct Row {\n    #[csv(skip, alias = \"first\", alias = \"second\")]\n    value: u32,\n}";
    let output = derive_csv_decode(source.parse().unwrap(), &parse_quote!(::coseva));
    let errors = diagnostics(output);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, "`alias` conflicts with `skip`; a skipped field has no CSV column");
    assert_eq!(&source[errors[0].1.clone()], "\"first\"");
}

#[test]
fn skip_conflicts_prioritize_rename_before_alias() {
    let source = r#"struct Row {
        #[csv(skip, rename = "renamed", alias = "aliased")]
        value: u32,
    }"#;
    let errors = diagnostics(derive_csv_decode(source.parse().expect("valid input"), &parse_quote!(::coseva)));
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, "`rename` conflicts with `skip`; a skipped field has no CSV column");
    assert_eq!(&source[errors[0].1.clone()], "rename");
}

#[test]
fn decode_impl_removes_generic_defaults_and_rewrites_inline_lifetime_bounds() {
    let output = derive_csv_decode(
        quote! {
            struct Row<'a, T: 'a = &'a str, const N: usize = 3> {
                value: &'a str,
                #[csv(skip)]
                unused: core::marker::PhantomData<T>,
            }
        },
        &parse_quote!(::coseva),
    );
    let file: File = syn::parse2(output).expect("expansion is valid Rust");
    let Item::Impl(item) = &file.items[0] else {
        panic!("derive emits an implementation");
    };
    let params: Vec<_> = item.generics.params.iter().collect();
    assert_eq!(params.len(), 3);
    let syn::GenericParam::Type(param) = params[1] else {
        panic!("second parameter is a type");
    };
    assert!(param.default.is_none());
    assert_eq!(quote!(#param).to_string(), "T : '__row");
    let syn::GenericParam::Const(param) = params[2] else {
        panic!("third parameter is a const");
    };
    assert!(param.default.is_none());
    assert_eq!(quote!(#param).to_string(), "const N : usize");
}
