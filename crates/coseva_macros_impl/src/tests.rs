// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{DeriveInput, Field, FieldsNamed, FieldsUnnamed, File, Ident, Item, Lifetime, Type, WhereClause, parse_quote, parse2};
use testing_aids::render_expansion;

use crate::attrs::{DecodeStrategy, FieldAttrs, RenameRule, parse_container_attrs, parse_field_attrs};
use crate::decode::expand_decode;
use crate::default_root;
use crate::encode::expand_encode;
use crate::shared::{FieldAccess, subst_lts_in_type, subst_lts_in_where_clause};

fn strip_snapshot_front_matter(snapshot: &str) -> &str {
    let rest = snapshot.strip_prefix("---\n").unwrap_or(snapshot);
    match rest.find("\n---\n") {
        Some(index) => &rest[index + 5..],
        None => snapshot,
    }
}

macro_rules! assert_embedded_snapshot {
    ($name:literal, $actual:expr) => {{
        let expected = strip_snapshot_front_matter(include_str!(concat!("snapshots/coseva_macros_impl__tests__", $name, ".snap")));
        assert_eq!($actual, expected, "macro expansion snapshot `{}` changed", $name);
    }};
}

/// Renders generated tokens with all whitespace removed so assertions do
/// not depend on `TokenStream` spacing.
fn packed(tokens: &TokenStream) -> String {
    tokens.to_string().replace([' ', '\n'], "")
}

fn decode(input: &DeriveInput) -> String {
    render_expansion(&expand_decode(input, &default_root()).unwrap())
}

fn encode(input: &DeriveInput) -> String {
    render_expansion(&expand_encode(input, &default_root()).unwrap())
}

fn decode_error(input: &DeriveInput) -> String {
    expand_decode(input, &default_root()).unwrap_err().to_string()
}

fn encode_error(input: &DeriveInput) -> String {
    expand_encode(input, &default_root()).unwrap_err().to_string()
}

#[test]
fn raw_identifier_field_name_strips_prefix() {
    let fields: FieldsNamed = parse_quote! { { r#type: String } };
    let field = fields.named.first().unwrap();
    assert_eq!(FieldAccess::from_field(field, 0).ident_str(), "type");
}

#[test]
fn tuple_struct_field_names_are_positional() {
    let fields: FieldsUnnamed = parse_quote! { (String, u32) };
    let second = fields.unnamed.iter().nth(1).unwrap();
    assert_eq!(FieldAccess::from_field(second, 1).ident_str(), "1");
}

#[test]
fn no_attributes_yields_all_defaults() {
    let FieldAttrs::Column(column) = parse_field_attrs(&[]).unwrap() else {
        panic!("expected column attributes");
    };
    assert!(column.rename.is_none());
    assert!(column.aliases.is_empty());
    assert!(matches!(column.decode, DecodeStrategy::Plain));
    assert!(column.format_with.is_none());
}

#[test]
fn non_csv_attributes_are_ignored() {
    let fields: FieldsNamed = parse_quote! { { #[doc = "hi"] #[serde(skip)] a: u32 } };
    let field = fields.named.first().unwrap();
    let attrs = parse_field_attrs(&field.attrs).unwrap();
    assert!(matches!(attrs, FieldAttrs::Column(_)));
}

#[test]
fn a_csv_attribute_after_an_unrelated_attribute_is_still_parsed() {
    let fields: FieldsNamed = parse_quote! { { #[doc = "hi"] #[csv(skip)] a: u32 } };
    let field = fields.named.first().unwrap();
    let attrs = parse_field_attrs(&field.attrs).unwrap();
    assert!(matches!(attrs, FieldAttrs::Skipped));
}

#[test]
fn every_supported_attribute_is_recognized() {
    // Use separate fields to cover mutually exclusive attributes.
    let fields: FieldsNamed = parse_quote! {
        {
            #[csv(rename = "Column", parse_with = "my::parse", format_with = "my::format")]
            a: u32,
            #[csv(default)]
            b: u32,
            #[csv(skip)]
            c: u32,
        }
    };
    let mut it = fields.named.iter();

    let FieldAttrs::Column(a) = parse_field_attrs(&it.next().unwrap().attrs).unwrap() else {
        panic!("expected column attributes for field a");
    };
    assert_eq!(a.rename.as_deref(), Some("Column"));
    assert!(matches!(a.decode, DecodeStrategy::ParseWith(_)));
    assert!(a.format_with.is_some());

    let FieldAttrs::Column(b) = parse_field_attrs(&it.next().unwrap().attrs).unwrap() else {
        panic!("expected column attributes for field b");
    };
    assert!(matches!(b.decode, DecodeStrategy::Default));

    let c = parse_field_attrs(&it.next().unwrap().attrs).unwrap();
    assert!(matches!(c, FieldAttrs::Skipped));
}

#[test]
fn a_repeated_single_valued_field_attribute_is_rejected() {
    for attribute in ["rename", "default", "skip", "parse_with", "format_with"] {
        let once: TokenStream = match attribute {
            "rename" => quote! { rename = "a" },
            "parse_with" => quote! { parse_with = "my::p" },
            "format_with" => quote! { format_with = "my::f" },
            other => {
                let ident = Ident::new(other, Span::call_site());
                quote! { #ident }
            }
        };
        let fields: FieldsNamed = parse_quote! { { #[csv(#once, #once)] a: u32 } };
        let field = fields.named.first().unwrap();
        let message = parse_field_attrs(&field.attrs).err().unwrap().to_string();
        assert!(message.contains(&format!("duplicate `{attribute}`")), "`{attribute}`: {message}");
    }
}

#[test]
fn a_repeated_alias_spelling_is_rejected_but_distinct_ones_are_kept() {
    let fields: FieldsNamed = parse_quote! { { #[csv(alias = "town", alias = "town")] a: u32 } };
    let field = fields.named.first().unwrap();
    let message = parse_field_attrs(&field.attrs).err().unwrap().to_string();
    assert!(message.contains("duplicate csv alias"), "{message}");

    let fields: FieldsNamed = parse_quote! { { #[csv(alias = "town", alias = "city")] a: u32 } };
    let field = fields.named.first().unwrap();
    let FieldAttrs::Column(attrs) = parse_field_attrs(&field.attrs).unwrap() else {
        panic!("expected column attributes");
    };
    let names: Vec<&str> = attrs.aliases.iter().map(|alias| alias.name.as_str()).collect();
    assert_eq!(names, ["town", "city"]);
}

#[test]
fn skip_conflicts_with_every_column_shaping_attribute() {
    for (other, name) in [
        (quote! { rename = "a" }, "rename"),
        (quote! { alias = "a" }, "alias"),
        (quote! { default }, "default"),
        (quote! { parse_with = "my::p" }, "parse_with"),
        (quote! { format_with = "my::f" }, "format_with"),
    ] {
        let fields: FieldsNamed = parse_quote! { { #[csv(skip, #other)] a: u32 } };
        let field = fields.named.first().unwrap();
        let message = parse_field_attrs(&field.attrs).err().unwrap().to_string();
        assert_eq!(
            message,
            format!("`{name}` conflicts with `skip`; a skipped field has no CSV column"),
            "{other}"
        );
    }
}

#[test]
fn default_conflicts_with_parse_with() {
    let fields: FieldsNamed = parse_quote! { { #[csv(default, parse_with = "my::p")] a: u32 } };
    let field = fields.named.first().unwrap();
    let message = parse_field_attrs(&field.attrs).err().unwrap().to_string();
    assert!(message.contains("`default` conflicts with `parse_with`"), "{message}");
}

#[test]
fn a_repeated_rename_all_is_rejected() {
    let input: DeriveInput = parse_quote! {
        #[csv(rename_all = "snake_case", rename_all = "kebab-case")]
        struct Row { a: u32 }
    };
    let message = parse_container_attrs(&input.attrs).err().unwrap().to_string();
    assert!(message.contains("duplicate `rename_all`"), "{message}");
}

#[test]
fn unsupported_attribute_is_rejected() {
    let fields: FieldsNamed = parse_quote! { { #[csv(bogus)] a: u32 } };
    let field = fields.named.first().unwrap();
    let message = parse_field_attrs(&field.attrs).err().unwrap().to_string();
    assert_eq!(message, "unsupported csv field attribute");
}

#[test]
fn container_attributes_default_to_no_renaming() {
    let container = parse_container_attrs(&[]).unwrap();
    assert_eq!(container.default_name("first_name"), "first_name");
}

#[test]
fn every_rename_all_rule_is_recognized() {
    let cases = [
        ("lowercase", "first_name"),
        ("UPPERCASE", "FIRST_NAME"),
        ("PascalCase", "FirstName"),
        ("camelCase", "firstName"),
        ("snake_case", "first_name"),
        ("SCREAMING_SNAKE_CASE", "FIRST_NAME"),
        ("kebab-case", "first-name"),
        ("SCREAMING-KEBAB-CASE", "FIRST-NAME"),
    ];
    for (rule, expected) in cases {
        let input: DeriveInput = parse_quote! {
            #[csv(rename_all = #rule)]
            struct Row { first_name: String }
        };
        let container = parse_container_attrs(&input.attrs).unwrap();
        assert_eq!(container.default_name("first_name"), expected, "rule `{rule}`");
    }
    assert_eq!(RenameRule::Pascal.apply("__first__name_"), "FirstName");
}

#[test]
fn an_unknown_rename_all_rule_is_rejected_and_lists_the_spellings() {
    let input: DeriveInput = parse_quote! {
        #[csv(rename_all = "SpongeCase")]
        struct Row { a: u32 }
    };
    let message = parse_container_attrs(&input.attrs).err().unwrap().to_string();
    assert_eq!(
        message,
        "unknown rename_all rule, expected one of: lowercase, UPPERCASE, PascalCase, camelCase, \
         snake_case, SCREAMING_SNAKE_CASE, kebab-case, SCREAMING-KEBAB-CASE"
    );
}

#[test]
fn an_unsupported_container_attribute_is_rejected() {
    let input: DeriveInput = parse_quote! {
        #[csv(bogus)]
        struct Row { a: u32 }
    };
    let message = parse_container_attrs(&input.attrs).err().unwrap().to_string();
    assert_eq!(message, "unsupported csv container attribute");
}

#[test]
fn a_field_attribute_is_not_accepted_on_the_container() {
    let input: DeriveInput = parse_quote! {
        #[csv(skip)]
        struct Row { a: u32 }
    };
    assert_eq!(
        parse_container_attrs(&input.attrs).err().unwrap().to_string(),
        "unsupported csv container attribute"
    );
}

#[test]
fn value_bearing_attributes_reject_a_missing_value() {
    for attribute in ["rename", "parse_with", "format_with"] {
        let ident = Ident::new(attribute, Span::call_site());
        let fields: FieldsNamed = parse_quote! { { #[csv(#ident)] a: u32 } };
        let field = fields.named.first().unwrap();
        assert_eq!(
            parse_field_attrs(&field.attrs).err().unwrap().to_string(),
            "expected `=`",
            "{attribute}"
        );
    }
}

#[test]
fn value_bearing_attributes_reject_a_non_string_value() {
    for attribute in ["rename", "parse_with", "format_with"] {
        let ident = Ident::new(attribute, Span::call_site());
        let fields: FieldsNamed = parse_quote! { { #[csv(#ident = 7)] a: u32 } };
        let field = fields.named.first().unwrap();
        assert_eq!(
            parse_field_attrs(&field.attrs).err().unwrap().to_string(),
            "expected string literal",
            "{attribute}"
        );
    }
}

#[test]
fn parse_with_rejects_a_malformed_path() {
    let fields: FieldsNamed = parse_quote! { { #[csv(parse_with = "1 + 1")] a: u32 } };
    let field = fields.named.first().unwrap();
    assert_eq!(
        parse_field_attrs(&field.attrs).err().unwrap().to_string(),
        "`parse_with` expects a function path: expected identifier"
    );
}

#[test]
fn format_with_rejects_a_malformed_path() {
    let fields: FieldsNamed = parse_quote! { { #[csv(format_with = "1 + 1")] a: u32 } };
    let field = fields.named.first().unwrap();
    assert_eq!(
        parse_field_attrs(&field.attrs).err().unwrap().to_string(),
        "`format_with` expects a function path: expected identifier"
    );
}

#[test]
fn substitution_borrows_unchanged_syntax_when_no_lifetimes_are_declared() {
    let ty: Type = parse_quote! { Vec<String> };
    let clause: WhereClause = parse_quote! { where T: Clone };
    let to: Lifetime = parse_quote! { '__row };
    assert!(matches!(subst_lts_in_type(&ty, &[], &to), Cow::Borrowed(_)));
    assert!(matches!(subst_lts_in_where_clause(&clause, &[], &to), Cow::Borrowed(_)));
}

#[test]
fn substitution_rewrites_only_the_named_lifetimes() {
    let ty: Type = parse_quote! { Cow<'a, [&'b str]> };
    let from: [Lifetime; 1] = [parse_quote! { 'a }];
    let to: Lifetime = parse_quote! { '__row };
    let rewritten = subst_lts_in_type(&ty, &from, &to);
    let rewritten: &Type = &rewritten;
    assert_eq!(packed(&quote! { #rewritten }), "Cow<'__row,[&'bstr]>");
}

#[test]
fn substitution_rewrites_every_struct_lifetime() {
    let ty: Type = parse_quote! { Cow<'a, [&'b str]> };
    let from: [Lifetime; 2] = [parse_quote! { 'a }, parse_quote! { 'b }];
    let to: Lifetime = parse_quote! { '__row };
    let rewritten = subst_lts_in_type(&ty, &from, &to);
    let rewritten: &Type = &rewritten;
    assert_eq!(packed(&quote! { #rewritten }), "Cow<'__row,[&'__rowstr]>");
}

#[test]
fn substitution_rewrites_where_clause_predicates() {
    let clause: WhereClause = parse_quote! { where T: 'a, &'b T: Copy };
    let from: [Lifetime; 2] = [parse_quote! { 'a }, parse_quote! { 'b }];
    let to: Lifetime = parse_quote! { '__row };
    let rewritten = subst_lts_in_where_clause(&clause, &from, &to);
    let rewritten: &WhereClause = &rewritten;
    assert_eq!(packed(&quote! { #rewritten }), "whereT:'__row,&'__rowT:Copy");
}

#[test]
fn substitution_leaves_higher_ranked_lifetimes_alone() {
    let clause: WhereClause = parse_quote! { where for<'x> T: Fn(&'x u8) -> &'a u8 };
    let from: [Lifetime; 1] = [parse_quote! { 'a }];
    let to: Lifetime = parse_quote! { '__row };
    let rewritten = subst_lts_in_where_clause(&clause, &from, &to);
    let rewritten: &WhereClause = &rewritten;
    assert_eq!(packed(&quote! { #rewritten }), "wherefor<'x>T:Fn(&'xu8)->&'__rowu8");
}

#[test]
fn unit_structs_are_rejected() {
    let input: DeriveInput = parse_quote! { struct Unit; };
    assert_eq!(decode_error(&input), "CsvDecode/CsvEncode cannot be derived for unit structs");
    assert_eq!(encode_error(&input), "CsvDecode/CsvEncode cannot be derived for unit structs");
}

#[test]
fn enums_are_rejected() {
    let input: DeriveInput = parse_quote! { enum Choice { A, B } };
    assert_eq!(decode_error(&input), "CsvDecode/CsvEncode cannot be derived for enums");
    assert_eq!(encode_error(&input), "CsvDecode/CsvEncode cannot be derived for enums");
}

#[test]
fn unions_are_rejected() {
    let input: DeriveInput = parse_quote! { union Overlap { a: u32, b: f32 } };
    assert_eq!(decode_error(&input), "CsvDecode/CsvEncode cannot be derived for unions");
    assert_eq!(encode_error(&input), "CsvDecode/CsvEncode cannot be derived for unions");
}

#[test]
fn more_than_one_lifetime_is_rejected() {
    let input: DeriveInput = parse_quote! {
        struct Two<'a, 'b> { a: &'a str, b: &'b str }
    };
    assert_eq!(decode_error(&input), "CsvDecode derive supports at most one lifetime parameter");
}

#[test]
fn a_field_attribute_error_propagates_out_of_both_derives() {
    let input: DeriveInput = parse_quote! {
        struct Bad { #[csv(bogus)] a: u32 }
    };
    assert_eq!(decode_error(&input), "unsupported csv field attribute");
    assert_eq!(encode_error(&input), "unsupported csv field attribute");
}

/// Covers both declaration-order positional decoding and named-field struct
/// initialization for an ordinary non-generic struct.
#[test]
fn plain_fields_decode_positionally_in_declaration_order() {
    let input: DeriveInput = parse_quote! {
        struct Row { first: String, second: u32 }
    };
    assert_embedded_snapshot!("plain_fields_decode_positionally_in_declaration_order", decode(&input));
}

#[test]
fn rename_changes_the_column_name_but_not_the_field() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(rename = "Given Name")] first: String }
    };
    assert_embedded_snapshot!("rename_changes_the_column_name_but_not_the_field", decode(&input));
}

#[test]
fn rename_all_renames_every_field() {
    let input: DeriveInput = parse_quote! {
        #[csv(rename_all = "PascalCase")]
        struct Row { first_name: String, total_count: u32 }
    };
    assert_embedded_snapshot!("rename_all_renames_every_field", decode(&input));
}

#[test]
fn an_explicit_rename_wins_over_rename_all() {
    let input: DeriveInput = parse_quote! {
        #[csv(rename_all = "PascalCase")]
        struct Row { first_name: String, #[csv(rename = "ZIP")] zip_code: String }
    };
    assert_embedded_snapshot!("an_explicit_rename_wins_over_rename_all", decode(&input));
}

#[test]
fn encode_applies_rename_all_identically() {
    let input: DeriveInput = parse_quote! {
        #[csv(rename_all = "kebab-case")]
        struct Row { first_name: String, #[csv(rename = "ZIP")] zip_code: String }
    };
    assert_embedded_snapshot!("encode_applies_rename_all_identically", encode(&input));
}

#[test]
fn aliases_are_collected_in_declaration_order() {
    let field: Field = parse_quote! {
        #[csv(rename = "pop", alias = "population", alias = "people")]
        count: u64
    };
    let FieldAttrs::Column(attrs) = parse_field_attrs(&field.attrs).unwrap() else {
        panic!("expected column attributes");
    };
    assert_eq!(attrs.rename.as_deref(), Some("pop"));
    let names: Vec<&str> = attrs.aliases.iter().map(|alias| alias.name.as_str()).collect();
    assert_eq!(names, ["population", "people"]);
}

#[test]
fn aliases_are_emitted_parallel_to_the_field_names() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(alias = "town")] city: String, pop: u64 }
    };
    assert_embedded_snapshot!("aliases_are_emitted_parallel_to_the_field_names", decode(&input));
}

/// The trait default stands in for the common no-alias case, so header
/// resolution can branch out of alias matching on an empty slice.
#[test]
fn a_struct_without_aliases_emits_no_override() {
    let input: DeriveInput = parse_quote! {
        struct Row { city: String, pop: u64 }
    };
    assert_embedded_snapshot!("a_struct_without_aliases_emits_no_override", decode(&input));
}

#[test]
fn encode_rejects_an_alias() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(alias = "town")] city: String }
    };
    let message = encode_error(&input);
    assert!(message.contains("applies to decoding only"), "{message}");
}

#[test]
fn encode_reports_the_first_alias_when_multiple_are_present() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(alias = "town", alias = "village")] city: String }
    };
    let message = encode_error(&input);
    assert!(message.contains(r#"alias = "town""#), "{message}");
    assert!(!message.contains("village"), "{message}");
}

#[test]
fn decode_rejects_an_alias_that_collides_with_any_claimed_name() {
    // The alias is reported whichever field is declared first.
    let inputs: [DeriveInput; 3] = [
        parse_quote! { struct Row { #[csv(alias = "b")] a: u32, b: u32 } },
        parse_quote! { struct Row { b: u32, #[csv(alias = "b")] a: u32 } },
        parse_quote! { struct Row { #[csv(alias = "b")] a: u32, #[csv(rename = "b")] c: u32 } },
    ];
    for input in &inputs {
        let message = decode_error(input);
        assert!(
            message.contains("the alias `b` of field `a` is already the CSV name of field"),
            "{message}"
        );
    }

    let message = decode_error(&parse_quote! {
        struct Row { #[csv(alias = "x")] a: u32, #[csv(alias = "x")] b: u32 }
    });
    assert!(
        message.contains("the alias `x` of field `b` is already an alias of field `a`"),
        "{message}"
    );

    let message = decode_error(&parse_quote! {
        struct Row { #[csv(rename = "pop", alias = "pop")] count: u32 }
    });
    assert!(
        message.contains("the alias `pop` repeats the CSV name of field `count`"),
        "{message}"
    );

    assert_embedded_snapshot!(
        "decode_rejects_an_alias_that_collides_with_any_claimed_name",
        decode(&parse_quote! {
            struct Row { #[csv(alias = "x")] a: u32, #[csv(alias = "y")] b: u32 }
        })
    );
}

#[test]
fn decode_and_encode_reject_duplicate_csv_name() {
    let input: DeriveInput = parse_quote! {
        struct Row {
            #[csv(rename = "dup")]
            a: u32,
            #[csv(rename = "dup")]
            b: u32,
        }
    };
    let dec_msg = decode_error(&input);
    assert!(dec_msg.contains("is already used by field `a`"), "{dec_msg}");
    let enc_msg = encode_error(&input);
    assert!(enc_msg.contains("is already used by field `a`"), "{enc_msg}");
}

#[test]
fn decode_and_encode_propagate_container_attr_error() {
    let input: DeriveInput = parse_quote! {
        #[csv(unknown_container_attr)]
        struct Row {
            a: u32,
        }
    };
    let dec_msg = decode_error(&input);
    assert!(dec_msg.contains("unsupported csv container attribute"), "{dec_msg}");
    let enc_msg = encode_error(&input);
    assert!(enc_msg.contains("unsupported csv container attribute"), "{enc_msg}");
}

#[test]
fn skipped_fields_consume_no_column() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(skip)] hidden: u32, shown: u32 }
    };
    assert_embedded_snapshot!("skipped_fields_consume_no_column", decode(&input));
}

#[test]
fn default_fields_expand_a_valid_decode_impl() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(default)] count: u32 }
    };
    let output = expand_decode(&input, &default_root()).unwrap();
    let file: File = parse2(output).unwrap();
    assert_eq!(file.items.len(), 1);
    assert!(matches!(file.items[0], Item::Impl(_)));
}

#[test]
fn parse_with_fields_call_the_custom_parser_and_map_its_error() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(parse_with = "my::parser")] value: u32 }
    };
    assert_embedded_snapshot!("parse_with_fields_call_the_custom_parser_and_map_its_error", decode(&input));
}

#[test]
fn tuple_structs_construct_positionally() {
    let input: DeriveInput = parse_quote! {
        struct Row(String, u32);
    };
    assert_embedded_snapshot!("tuple_structs_construct_positionally", decode(&input));
}

#[test]
fn the_struct_lifetime_is_replaced_with_the_row_lifetime() {
    let input: DeriveInput = parse_quote! {
        struct Row<'a> { name: &'a str }
    };
    assert_embedded_snapshot!("the_struct_lifetime_is_replaced_with_the_row_lifetime", decode(&input));
}

#[test]
fn type_and_const_parameters_and_where_clauses_are_preserved() {
    let input: DeriveInput = parse_quote! {
        struct Row<'a, T, const N: usize> where T: Clone { name: &'a str, value: T }
    };
    assert_embedded_snapshot!("type_and_const_parameters_and_where_clauses_are_preserved", decode(&input));
}

#[test]
fn encode_visits_each_field_positionally() {
    let input: DeriveInput = parse_quote! {
        struct Row { first: String, second: u32 }
    };
    assert_embedded_snapshot!("encode_visits_each_field_positionally", encode(&input));
}

#[test]
fn encode_omits_skipped_fields_and_renumbers_the_rest() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(skip)] hidden: u32, shown: u32 }
    };
    assert_embedded_snapshot!("encode_omits_skipped_fields_and_renumbers_the_rest", encode(&input));
}

#[test]
fn encode_honors_rename() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(rename = "Total")] total: u32 }
    };
    assert_embedded_snapshot!("encode_honors_rename", encode(&input));
}

#[test]
fn format_with_fields_are_rendered_by_the_custom_formatter() {
    let input: DeriveInput = parse_quote! {
        struct Row { #[csv(format_with = "my::render")] value: u32 }
    };
    assert_embedded_snapshot!("format_with_fields_are_rendered_by_the_custom_formatter", encode(&input));
}

#[test]
fn encode_supports_tuple_structs() {
    let input: DeriveInput = parse_quote! { struct Row(String, u32); };
    assert_embedded_snapshot!("encode_supports_tuple_structs", encode(&input));
}

#[test]
fn encode_preserves_generics_and_where_clauses() {
    let input: DeriveInput = parse_quote! {
        struct Row<'a, T, const N: usize> where T: Clone { name: &'a str, value: T }
    };
    assert_embedded_snapshot!("encode_preserves_generics_and_where_clauses", encode(&input));
}

#[test]
fn decode_emits_a_fused_path_with_the_decoded_field_count() {
    let input: DeriveInput = parse_quote! {
        struct Row {
            city: String,
            #[csv(skip)] ignored: u8,
            count: u32,
        }
    };
    assert_embedded_snapshot!("decode_emits_a_fused_path_with_the_decoded_field_count", decode(&input));
}
