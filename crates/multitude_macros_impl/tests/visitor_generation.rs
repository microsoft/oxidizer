// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public derive entrypoint oracles for complete generated visitors.

use std::collections::{HashMap, HashSet};

use multitude_macros_impl::derive_deserialize_in;
use proc_macro2::TokenStream;
use quote::{ToTokens as _, quote};
use syn::parse_quote;
use syn::visit::Visit as _;

#[derive(Default)]
struct StringArms(Vec<(String, syn::Expr)>);

impl<'ast> syn::visit::Visit<'ast> for StringArms {
    fn visit_arm(&mut self, i: &'ast syn::Arm) {
        if let syn::Pat::Lit(syn::ExprLit {
            lit: syn::Lit::Str(name), ..
        }) = &i.pat
        {
            self.0.push((name.value(), (*i.body).clone()));
        }
        syn::visit::visit_arm(self, i);
    }
}

#[derive(Default)]
/// Records methods implemented by generated deserialization visitors.
struct VisitorDefinitions(HashMap<String, HashSet<String>>);

impl<'ast> syn::visit::Visit<'ast> for VisitorDefinitions {
    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if i.trait_
            .as_ref()
            .is_some_and(|(path, _)| path.segments.last().is_some_and(|segment| segment.ident == "Visitor"))
            && let syn::Type::Path(visitor_type) = &*i.self_ty
            && let Some(visitor_type) = visitor_type.path.segments.last()
        {
            self.0
                .entry(visitor_type.ident.to_string())
                .or_default()
                .extend(i.items.iter().filter_map(|item| {
                    let syn::ImplItem::Fn(method) = item else {
                        return None;
                    };
                    Some(method.sig.ident.to_string())
                }));
        }
        syn::visit::visit_item_impl(self, i);
    }
}

fn ok_variant(value: &syn::Expr) -> Option<&syn::Ident> {
    let syn::Expr::Call(call) = value else {
        return None;
    };
    let syn::Expr::Path(path) = &*call.func else {
        return None;
    };
    path.path.segments.last().filter(|segment| segment.ident == "Ok")?;
    let syn::Expr::Path(value) = call.args.first()? else {
        return None;
    };
    value.path.segments.last().map(|segment| &segment.ident)
}

#[test]
fn field_and_variant_identifiers_emit_string_arms_not_just_byte_string_arms() {
    let field_output = derive_deserialize_in(
        quote! {
            struct Packet {
                #[serde(rename = "wire", alias = "legacy")]
                value: u8,
            }
        },
        &parse_quote!(::multitude::de),
    );
    let field_file = syn::parse2(field_output).unwrap();
    let mut arms = StringArms::default();
    arms.visit_file(&field_file);
    assert_eq!(arms.0.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["wire", "legacy"]);
    assert_eq!(arms.0[0].1.to_token_stream().to_string(), arms.0[1].1.to_token_stream().to_string());
    let field_discriminator = ok_variant(&arms.0[0].1).expect("the wire name must select a field discriminator");
    let field_arm = match_arm_for_discriminator(&field_file, "visit_map", field_discriminator)
        .expect("generated visit_map must handle the field discriminator");
    let mut field_calls = Calls::default();
    field_calls.visit_expr(&field_arm.body);
    assert!(
        field_calls.0.iter().any(|call| call.function == "next_value_seed"),
        "the field discriminator must route wire names to a value-consuming map arm"
    );
    assert!(
        !field_arm.body.to_token_stream().to_string().contains("IgnoredAny"),
        "the recognized field arm must not discard its value"
    );

    let variant_output = derive_deserialize_in(
        quote! {
            enum Packet {
                #[serde(rename = "wire", alias = "legacy")]
                Value,
            }
        },
        &parse_quote!(::multitude::de),
    );
    let variant_file = syn::parse2(variant_output).unwrap();
    arms = StringArms::default();
    arms.visit_file(&variant_file);
    assert_eq!(arms.0.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["wire", "legacy"]);
    assert_eq!(arms.0[0].1.to_token_stream().to_string(), arms.0[1].1.to_token_stream().to_string());
    let variant_discriminator = ok_variant(&arms.0[0].1).expect("the wire name must select a variant discriminator");
    let variant_arm = match_arm_for_discriminator(&variant_file, "visit_enum", variant_discriminator)
        .expect("generated visit_enum must handle the variant discriminator");
    let mut variant_calls = Calls::default();
    variant_calls.visit_expr(&variant_arm.body);
    assert!(
        variant_calls.0.iter().any(|call| call.function == "unit_variant"),
        "the variant discriminator must route wire names through the unit-variant visitor"
    );
    let mut paths = ExpressionPaths::default();
    paths.visit_expr(&variant_arm.body);
    assert!(
        paths.0.iter().any(|path| {
            let mut segments = path.segments.iter();
            segments.next().is_some_and(|segment| segment.ident == "Packet")
                && segments.next().is_some_and(|segment| segment.ident == "Value")
                && segments.next().is_none()
        }),
        "the variant arm must construct Packet::Value"
    );
}

/// Finds the arm in one generated visitor method selected by a discriminator.
fn match_arm_for_discriminator(file: &syn::File, method_name: &str, discriminator: &syn::Ident) -> Option<syn::Arm> {
    let mut finder = VisitorArmFinder {
        method_name,
        discriminator,
        arm: None,
    };
    finder.visit_file(file);
    finder.arm
}

/// Locates a discriminator arm in visitor methods nested inside generated const blocks.
struct VisitorArmFinder<'a> {
    method_name: &'a str,
    discriminator: &'a syn::Ident,
    arm: Option<syn::Arm>,
}

impl<'ast> syn::visit::Visit<'ast> for VisitorArmFinder<'_> {
    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if self.arm.is_none() {
            for item in &i.items {
                let syn::ImplItem::Fn(method) = item else {
                    continue;
                };
                if method.sig.ident != self.method_name {
                    continue;
                }
                let mut all_arms = EnumArms::default();
                all_arms.visit_block(&method.block);
                self.arm = all_arms
                    .0
                    .into_iter()
                    .find(|arm| path_pattern_last_ident(&arm.pat).is_some_and(|ident| ident == self.discriminator));
            }
        }
        syn::visit::visit_item_impl(self, i);
    }
}

fn generated(input: TokenStream) -> String {
    let output = derive_deserialize_in(input, &parse_quote!(::multitude::de));
    syn::parse2::<syn::File>(output.clone()).expect("valid derive fixtures must generate syntactically valid Rust");
    output.to_string().split_whitespace().collect()
}

fn contains(output: &str, expected: &TokenStream) {
    let expected = expected.to_string().split_whitespace().collect::<String>();
    assert!(output.contains(&expected), "missing {expected} in {output}");
}

#[test]
fn byte_identifier_visitors_retain_each_field_and_variant_alias() {
    let fields = generated(quote! {
        struct Packet {
            #[serde(rename = "wire", alias = "legacy")]
            value: u8,
        }
    });
    contains(
        &fields,
        &quote!(b"wire" => ::core::result::Result::Ok(__MultitudeFieldForPacket::Field0)),
    );
    contains(
        &fields,
        &quote!(b"legacy" => ::core::result::Result::Ok(__MultitudeFieldForPacket::Field0)),
    );
    let variants = generated(quote! {
        enum Packet {
            #[serde(rename = "wire", alias = "legacy")]
            Value,
        }
    });
    contains(
        &variants,
        &quote!(b"wire" => ::core::result::Result::Ok(__MultitudeVariantForPacket::Variant0)),
    );
    contains(
        &variants,
        &quote!(b"legacy" => ::core::result::Result::Ok(__MultitudeVariantForPacket::Variant0)),
    );
}

#[test]
fn conflicting_field_modes_report_the_first_attribute_source() {
    for (attributes, first) in [
        (
            r#"#[serde(deserialize_with = "decode")] #[multitude(via_serde)]"#,
            r#"#[serde(deserialize_with = "decode")]"#,
        ),
        (r"#[serde(skip)] #[multitude(via_serde)]", r"#[serde(skip)]"),
    ] {
        let input = format!("struct Packet {{ {attributes} value: u8 }}")
            .parse()
            .expect("the conflicting attribute fixture is valid Rust token syntax");
        let output = derive_deserialize_in(input, &parse_quote!(::multitude::de));
        assert!(output.to_string().contains("compile_error"));
        let mut tokens = output.into_iter();
        let start = tokens.next().expect("a diagnostic contains a compile_error invocation").span();
        let end = tokens.last().expect("a diagnostic contains more than one token").span();
        let source = start
            .join(end)
            .expect("the diagnostic endpoints originate in the same parsed attribute")
            .source_text()
            .expect("the source of parsed attribute tokens remains available");
        assert_eq!(source, first);
    }
}

#[test]
fn public_named_visitor_keeps_both_default_sources_and_all_wire_names() {
    let output = generated(quote! {
        #[serde(default = "defaults", deny_unknown_fields)]
        struct Packet {
            #[serde(rename = "wire_a", alias = "old_a", default = "field_default")]
            a: u16,
            #[serde(skip)]
            ignored: u8,
            b: u32,
        }
    });
    contains(
        &output,
        &quote!(
            const __MultitudeFieldForPacket_FIELDS: &[&str] = &["wire_a", "old_a", "b"];
        ),
    );
    contains(
        &output,
        &quote!("wire_a" => ::core::result::Result::Ok(__MultitudeFieldForPacket::Field0)),
    );
    contains(
        &output,
        &quote!("old_a" => ::core::result::Result::Ok(__MultitudeFieldForPacket::Field0)),
    );
    contains(&output, &quote!(__E::unknown_field(__value, __MultitudeFieldForPacket_FIELDS)));
    contains(
        &output,
        &quote!(let Packet { ignored: __container_default1, b: __container_default2, .. } = defaults();),
    );
    contains(
        &output,
        &quote! {
            ignored: match __container_default1 {
                ::core::option::Option::Some(__value) => __value,
                ::core::option::Option::None => ::core::unreachable!(),
            }
        },
    );
    contains(
        &output,
        &quote! {
            b: match __field2 {
                ::core::option::Option::Some(__value) => __value,
                ::core::option::Option::None => match __container_default2 {
                    ::core::option::Option::Some(__value) => __value,
                    ::core::option::Option::None => ::core::unreachable!(),
                },
            }
        },
    );
    contains(
        &output,
        &quote! {
            let __field1 = match __container_default1 {
                ::core::option::Option::Some(__value) => __value,
                ::core::option::Option::None => ::core::unreachable!(),
            };
        },
    );
    contains(
        &output,
        &quote! {
            let __field2 = match __Serde::de::SeqAccess::next_element_seed(
                &mut __seq,
                ::multitude::de::DeserializeInSeed::<u32, __A>::new(self.arena)
            )? {
                ::core::option::Option::Some(__value) => __value,
                ::core::option::Option::None => match __container_default2 {
                    ::core::option::Option::Some(__value) => __value,
                    ::core::option::Option::None => ::core::unreachable!(),
                },
            };
        },
    );
    assert!(
        output.contains("Deserializer::deserialize_struct(deserializer,\"Packet\",&[\"wire_a\",\"old_a\",\"b\"],"),
        "{output}"
    );
    assert!(output.contains("fnvisit_seq<__S>(self,mut__seq:__S)"), "{output}");
    assert!(!output.contains("__container_default0"), "{output}");
    assert!(!output.contains("letmut__field1="), "{output}");
    assert_eq!(
        output
            .matches("__E::unknown_field(__value,__MultitudeFieldForPacket_FIELDS)")
            .count(),
        2,
        "{output}"
    );
    assert!(output.contains("::core::option::Option::None=>field_default()"), "{output}");
    assert!(
        output.contains("::core::option::Option::None=>match__container_default2"),
        "{output}"
    );
}

#[test]
fn public_skipped_fields_do_not_request_values_or_container_defaults() {
    let output = generated(quote! {
        struct Plain {
            #[serde(skip)]
            ignored: u8,
            kept: u16,
        }
    });
    contains(&output, &quote!(ignored: ::core::default::Default::default()));
    contains(&output, &quote!(let __field0 = ::core::default::Default::default();));
    assert!(!output.contains("__container_default"), "{output}");
    assert!(output.contains("fnvisit_seq<__S>(self,mut__seq:__S)"), "{output}");
    let tuple = generated(quote! {
        struct Tuple(#[serde(skip)] u8, u16);
    });
    assert!(tuple.contains("Ok(Tuple(::core::default::Default::default(),match"), "{tuple}");
    assert!(
        tuple.contains("Deserializer::deserialize_tuple_struct(deserializer,\"Tuple\",1usize,"),
        "{tuple}"
    );
    let skipped = generated(quote! {
        struct Skipped {
            #[serde(skip)]
            first: u8,
            #[serde(skip)]
            second: u16,
        }
    });
    assert!(skipped.contains("fnvisit_seq<__S>(self,_:__S)"), "{skipped}");
    assert!(!skipped.contains("SeqAccess::next_element_seed"), "{skipped}");
}

#[test]
fn public_enum_retains_payload_visitor_definitions_and_deserializer_name_lists() {
    let output = derive_deserialize_in(
        quote! {
        enum Choices {
            Named {
                #[serde(alias = "old_x")]
                x: u8,
            },
            Pair(u16, u32),
            Unit,
        }
        },
        &parse_quote!(::multitude::de),
    );
    let parsed: syn::File = syn::parse2(output).unwrap();
    let mut arms = StringArms::default();
    arms.visit_file(&parsed);
    let named = arms.0.iter().find(|(name, _)| name == "Named").unwrap();
    let named_variant = ok_variant(&named.1).unwrap();

    let mut enum_arms = EnumArms::default();
    enum_arms.visit_file(&parsed);
    let named_arm = enum_arms
        .0
        .iter()
        .find(|arm| path_pattern_last_ident(&arm.pat).is_some_and(|ident| ident == named_variant))
        .unwrap();
    let mut named_calls = Calls::default();
    named_calls.visit_expr(&named_arm.body);
    let named_call = named_calls
        .0
        .iter()
        .find(|call| call.function == "struct_variant")
        .expect("the Named discriminator must select its struct payload visitor");
    assert_eq!(string_array(named_call.arguments.get(1)), ["x", "old_x"]);

    let mut visitor_definitions = VisitorDefinitions::default();
    visitor_definitions.visit_file(&parsed);
    let mut calls = Calls::default();
    calls.visit_file(&parsed);
    let enum_call = calls.0.iter().find(|call| call.function == "deserialize_enum").unwrap();
    let enum_visitor = struct_expression_type(enum_call.arguments.get(3)).unwrap();
    let enum_visitor_name = enum_visitor.to_string();
    assert!(
        visitor_definitions
            .0
            .get(&enum_visitor_name)
            .is_some_and(|methods| methods.contains("visit_enum")),
        "the main enum visitor must provide visit_enum"
    );
    let struct_visitor = struct_expression_type(named_call.arguments.get(2)).unwrap();
    let struct_visitor_name = struct_visitor.to_string();
    let struct_methods = visitor_definitions.0.get(&struct_visitor_name).unwrap();
    assert!(struct_methods.contains("visit_map"));
    assert!(struct_methods.contains("visit_seq"));

    assert!(matches!(
        enum_call.arguments.get(1),
        Some(syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(name),
            ..
        })) if name.value() == "Choices"
    ));
    assert_eq!(string_array(enum_call.arguments.get(2)), ["Named", "Pair", "Unit"]);
    let tuple_call = calls
        .0
        .iter()
        .find(|call| {
            call.function == "tuple_variant"
                && matches!(
                    call.arguments.get(1),
                    Some(syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(value),
                        ..
                    })) if value.base10_parse::<usize>().unwrap() == 2
                )
        })
        .unwrap();
    let tuple_visitor = struct_expression_type(tuple_call.arguments.get(2)).unwrap();
    assert_ne!(tuple_visitor, struct_visitor);
    let tuple_visitor_name = tuple_visitor.to_string();
    assert!(
        visitor_definitions
            .0
            .get(&tuple_visitor_name)
            .is_some_and(|methods| methods.contains("visit_seq"))
    );
}

#[derive(Default)]
/// Records match arms so discriminator routing can be checked structurally.
struct EnumArms(Vec<syn::Arm>);

impl<'ast> syn::visit::Visit<'ast> for EnumArms {
    fn visit_arm(&mut self, i: &'ast syn::Arm) {
        self.0.push(i.clone());
        syn::visit::visit_arm(self, i);
    }
}

#[derive(Default)]
/// Records expression paths so generated construction can be checked structurally.
struct ExpressionPaths(Vec<syn::Path>);

impl<'ast> syn::visit::Visit<'ast> for ExpressionPaths {
    fn visit_expr_path(&mut self, i: &'ast syn::ExprPath) {
        self.0.push(i.path.clone());
        syn::visit::visit_expr_path(self, i);
    }
}

fn path_pattern_last_ident(pattern: &syn::Pat) -> Option<&syn::Ident> {
    let syn::Pat::Path(path) = pattern else {
        return None;
    };
    path.path.segments.last().map(|segment| &segment.ident)
}

fn struct_expression_type(expression: Option<&syn::Expr>) -> Option<&syn::Ident> {
    let syn::Expr::Struct(value) = expression? else {
        return None;
    };
    Some(&value.path.segments.last()?.ident)
}

#[derive(Default)]
/// Records generated calls whose argument shapes carry deserialization behavior.
struct Calls(Vec<Call>);

/// Captures one generated call without preserving source text formatting.
struct Call {
    function: String,
    arguments: Vec<syn::Expr>,
}

impl<'ast> syn::visit::Visit<'ast> for Calls {
    fn visit_expr_call(&mut self, i: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*i.func
            && path.qself.is_none()
            && let Some(function) = path.path.segments.last()
        {
            self.0.push(Call {
                function: function.ident.to_string(),
                arguments: i.args.iter().cloned().collect(),
            });
        }
        syn::visit::visit_expr_call(self, i);
    }
}

fn string_array(expression: Option<&syn::Expr>) -> Vec<String> {
    let Some(expression) = expression else {
        return Vec::new();
    };
    let expression = match expression {
        syn::Expr::Reference(reference) => &*reference.expr,
        syn::Expr::Group(group) => &*group.expr,
        syn::Expr::Paren(paren) => &*paren.expr,
        _ => expression,
    };
    let syn::Expr::Array(array) = expression else {
        return Vec::new();
    };
    array
        .elems
        .iter()
        .filter_map(|expression| {
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value), ..
            }) = expression
            else {
                return None;
            };
            Some(value.value())
        })
        .collect()
}
