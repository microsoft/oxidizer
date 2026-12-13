// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Complete expansion and diagnostic snapshots for the public derive entry points.

use std::fmt::Write;
use std::ops::Range;
use std::path::Path;
use std::{env, fs};

use coseva_macros_impl::{derive_csv_decode, derive_csv_encode};
use insta::{assert_snapshot, with_settings};
use proc_macro2::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{DeriveInput, File, GenericParam, Item, LitStr, Token, TypeParamBound, parse_file, parse_quote, parse2};
use testing_aids::render_expansion;

#[expect(clippy::panic, reason = "unexpected output must fail the diagnostic test")]
fn diagnostics(tokens: TokenStream) -> Vec<(String, Range<usize>)> {
    let file: File = parse2(tokens).expect("macro output must parse as a Rust file");
    assert!(!file.items.is_empty(), "a rejection must emit a diagnostic");
    file.items
        .into_iter()
        .map(|item| {
            let Item::Macro(item) = item else {
                panic!("a rejected input must emit only compile_error! invocations");
            };
            assert_eq!(
                item.mac.path.segments.last().expect("macro path is non-empty").ident,
                "compile_error"
            );
            let message: LitStr = parse2(item.mac.tokens).expect("compile_error! takes a string literal");
            (message.value(), message.span().byte_range())
        })
        .collect()
}

fn strip_snapshot_front_matter(snapshot: &str) -> &str {
    let rest = snapshot.strip_prefix("---\n").unwrap_or(snapshot);
    match rest.find("\n---\n") {
        Some(index) => &rest[index + 5..],
        None => snapshot,
    }
}

/// Verifies a snapshot without mutating the checkout unless `INSTA_UPDATE`
/// explicitly requests snapshot updates.
#[expect(clippy::panic, reason = "missing snapshot file must fail the test with its path")]
fn assert_snapshot_read_only(name: &str, actual: &str, description: Option<&str>) {
    let update_requested = matches!(
        env::var("INSTA_UPDATE").ok().as_deref(),
        Some("always" | "new" | "unseen" | "force")
    );
    if update_requested {
        if let Some(description) = description {
            with_settings!({ description => description, omit_expression => true }, {
                assert_snapshot!(name, actual);
            });
        } else {
            with_settings!({ omit_expression => true }, {
                assert_snapshot!(name, actual);
            });
        }
        return;
    }

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("coseva_macros_impl_entry_points__{name}.snap"));
    let snapshot = fs::read_to_string(&path).unwrap_or_else(|error| panic!("failed to read snapshot {}: {error}", path.display()));
    let expected = strip_snapshot_front_matter(&snapshot);
    assert_eq!(
        actual, expected,
        "snapshot `{name}` mismatch (run with INSTA_UPDATE=always to update)"
    );
}

fn format_source_span(source: &str, range: Range<usize>) -> String {
    let excerpt = &source[range.clone()];
    let line_start = source[..range.start].rfind('\n').map_or(0, |index| index + 1);
    let first_line_end = source[line_start..].find('\n').map_or(source.len(), |offset| line_start + offset);
    let col_start = range.start - line_start;
    if range.end <= first_line_end {
        let line = &source[line_start..first_line_end];
        let col_end = range.end - line_start;
        format!("span {col_start}..{col_end} in {line:?}: {excerpt:?}")
    } else {
        let last_line_end = source[range.end..].find('\n').map_or(source.len(), |offset| range.end + offset);
        let span_lines = &source[line_start..last_line_end];
        let rel_end = range.end - line_start;
        format!("span {col_start}..{rel_end} in {span_lines:?}: {excerpt:?}")
    }
}

struct CrateRootCollector {
    uses_expected_root: bool,
    uses_default_coseva: bool,
    expected_root: &'static str,
}

impl<'ast> Visit<'ast> for CrateRootCollector {
    fn visit_path(&mut self, i: &'ast syn::Path) {
        if let Some(first) = i.segments.first() {
            if i.leading_colon.is_some() && first.ident == self.expected_root {
                self.uses_expected_root = true;
            }
            if first.ident == "coseva" {
                self.uses_default_coseva = true;
            }
        }
        visit::visit_path(self, i);
    }
}

#[test]
fn the_entry_points_honor_the_supplied_crate_root() {
    let input = quote! { struct Row { a: u32 } };
    let root: syn::Path = parse_quote!(::renamed);

    for (label, output) in [
        ("decode", derive_csv_decode(input.clone(), &root)),
        ("encode", derive_csv_encode(input, &root)),
    ] {
        let file: File = parse2(output).unwrap();
        assert_eq!(file.items.len(), 1, "{label} emits one impl item");
        assert!(matches!(file.items[0], Item::Impl(_)), "{label} emits an impl item");

        let mut collector = CrateRootCollector {
            uses_expected_root: false,
            uses_default_coseva: false,
            expected_root: "renamed",
        };
        collector.visit_file(&file);
        assert!(collector.uses_expected_root, "{label} must emit `::renamed` paths");
        assert!(!collector.uses_default_coseva, "{label} must not fall back to `::coseva`");
    }
}

#[test]
fn malformed_inputs_emit_complete_diagnostics() {
    for (name, source) in [
        ("invalid_tokens", "this is not a struct"),
        ("empty_input", ""),
        ("incomplete_struct", "struct"),
    ] {
        let input: TokenStream = source.parse().unwrap();
        let root = parse_quote!(::coseva);
        let decode_output = derive_csv_decode(input.clone(), &root);
        let encode_output = derive_csv_encode(input, &root);

        _ = diagnostics(decode_output.clone());
        _ = diagnostics(encode_output.clone());

        let decode_rendered = render_expansion(&decode_output);
        let encode_rendered = render_expansion(&encode_output);
        assert_eq!(decode_rendered, encode_rendered);
        assert_snapshot_read_only(name, &decode_rendered, None);
    }
}

#[test]
fn rejected_inputs_snapshot_the_entire_error_and_its_source() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inputs");
    let mut paths: Vec<_> = fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    assert!(!paths.is_empty(), "diagnostic input directory must not be empty");
    for path in paths {
        let source = fs::read_to_string(&path).unwrap();
        let file = parse_file(&source).unwrap();
        let mut expansions = String::new();
        let mut derives = 0;
        for item in file.items {
            let (Item::Struct(_) | Item::Enum(_) | Item::Union(_)) = item else {
                continue;
            };
            let input: DeriveInput = parse2(quote!(#item)).unwrap();
            for attribute in &input.attrs {
                if attribute.path().is_ident("derive") {
                    let names = attribute
                        .parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
                        .unwrap();
                    for name in names {
                        let root = parse_quote!(::coseva);
                        let output = if name.is_ident("CsvDecode") {
                            derive_csv_decode(quote!(#input), &root)
                        } else {
                            assert!(name.is_ident("CsvEncode"), "unexpected derive in {path:?}");
                            derive_csv_encode(quote!(#input), &root)
                        };
                        writeln!(expansions, "{}", render_expansion(&output)).unwrap();
                        for (_, range) in diagnostics(output) {
                            writeln!(expansions, "{}", format_source_span(&source, range)).unwrap();
                        }
                        derives += 1;
                    }
                }
            }
        }
        assert!(derives > 0, "input has no derive: {path:?}");
        let name = path.file_stem().unwrap().to_str().unwrap();
        assert_snapshot_read_only(name, &expansions, Some(&source));
    }
}

#[test]
#[should_panic(expected = "the expansion parses as a Rust file")]
fn malformed_expansions_cannot_be_accepted_as_snapshots() {
    _ = render_expansion(&quote!(1 + 1));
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
    let errors = diagnostics(derive_csv_decode(source.parse().unwrap(), &parse_quote!(::coseva)));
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
    let file: File = parse2(output).unwrap();
    let Item::Impl(item) = &file.items[0] else {
        panic!("derive emits an implementation");
    };
    let params: Vec<_> = item.generics.params.iter().collect();
    assert_eq!(params.len(), 3);
    let GenericParam::Lifetime(impl_lifetime) = params[0] else {
        panic!("first parameter is the declared row lifetime");
    };
    let GenericParam::Type(param) = params[1] else {
        panic!("second parameter is a type");
    };
    assert_eq!(param.ident, "T");
    assert!(param.default.is_none());
    assert_eq!(param.bounds.len(), 1);
    assert!(matches!(
        &param.bounds[0],
        TypeParamBound::Lifetime(bound_lt) if bound_lt == &impl_lifetime.lifetime
    ));
    let GenericParam::Const(param) = params[2] else {
        panic!("third parameter is a const");
    };
    assert!(param.default.is_none());
    assert_eq!(quote!(#param).to_string(), "const N : usize");
}
