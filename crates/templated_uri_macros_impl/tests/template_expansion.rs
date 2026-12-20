// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-process URI template expansion contracts.

use proc_macro2::{TokenStream, TokenTree};
use quote::quote;
use syn::parse::Parser as _;
use syn::spanned::Spanned;
use syn::visit::Visit as _;
use syn::{Expr, ExprCall, Member, Stmt};
use templated_uri_macros_impl::{raw_derive_impl, templated_paq_impl, uri_param_derive_impl};

/// Collects generated expressions without naming the local bindings they use.
#[derive(Default)]
struct GeneratedExpressions {
    calls: Vec<syn::ExprCall>,
    ifs: Vec<syn::ExprIf>,
    methods: Vec<syn::ExprMethodCall>,
    macros: Vec<syn::ExprMacro>,
    redaction_bounds: bool,
    redaction_calls: bool,
}

impl<'ast> syn::visit::Visit<'ast> for GeneratedExpressions {
    fn visit_expr_call(&mut self, i: &'ast syn::ExprCall) {
        self.redaction_calls |= is_redacted_display_call(i);
        self.calls.push(i.clone());
        syn::visit::visit_expr_call(self, i);
    }

    fn visit_expr_method_call(&mut self, i: &'ast syn::ExprMethodCall) {
        self.methods.push(i.clone());
        syn::visit::visit_expr_method_call(self, i);
    }

    fn visit_expr_if(&mut self, i: &'ast syn::ExprIf) {
        self.ifs.push(i.clone());
        syn::visit::visit_expr_if(self, i);
    }

    fn visit_expr_macro(&mut self, i: &'ast syn::ExprMacro) {
        self.macros.push(i.clone());
        syn::visit::visit_expr_macro(self, i);
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if let Some(clause) = &i.generics.where_clause {
            self.redaction_bounds |= clause.predicates.iter().any(|predicate| {
                let syn::WherePredicate::Type(bound) = predicate else {
                    return false;
                };
                bound.bounds.iter().any(|bound| {
                    let syn::TypeParamBound::Trait(bound) = bound else {
                        return false;
                    };
                    bound.path.segments.last().is_some_and(|segment| segment.ident == "RedactedDisplay")
                })
            });
        }
        syn::visit::visit_item_impl(self, i);
    }
}

/// Collects generated expressions from already-parsed macro output.
fn generated_expressions_from_file(file: &syn::File) -> GeneratedExpressions {
    let mut expressions = GeneratedExpressions::default();
    expressions.visit_file(file);
    expressions
}

fn call_name(call: &syn::ExprCall) -> Option<&syn::Ident> {
    let syn::Expr::Path(path) = &*call.func else {
        return None;
    };
    path.path.segments.last().map(|segment| &segment.ident)
}

/// Reports whether an expression is a single-segment path with the expected identifier.
fn is_path_named(value: &syn::Expr, name: &str) -> bool {
    matches!(
        value,
        syn::Expr::Path(path) if path.qself.is_none()
            && path.path.segments.len() == 1
            && path.path.segments[0].ident == name
    )
}

/// Extracts the identifier from a local single-segment path.
fn single_segment_path_ident(value: &syn::Expr) -> Option<&syn::Ident> {
    let syn::Expr::Path(path) = value else {
        return None;
    };
    if path.qself.is_some() || path.path.segments.len() != 1 {
        return None;
    }
    Some(&path.path.segments[0].ident)
}

/// Reports whether an expression reads the named field from the rendered receiver.
fn is_self_field(value: &syn::Expr, name: &str) -> bool {
    let syn::Expr::Field(field) = value else {
        return false;
    };
    is_path_named(&field.base, "self") && matches!(&field.member, Member::Named(member) if member == name)
}

/// Recognizes the generated condition that emits a separator after the first value.
fn is_not_first(value: &syn::Expr) -> bool {
    matches!(
        value,
        syn::Expr::Unary(unary)
            if matches!(unary.op, syn::UnOp::Not(_)) && is_path_named(&unary.expr, "__first")
    )
}

/// Collects the generated expressions nested in one syntax block.
fn block_expressions(block: &syn::Block) -> GeneratedExpressions {
    let mut expressions = GeneratedExpressions::default();
    expressions.visit_block(block);
    expressions
}

/// Finds the generated method that appends the template to a caller-owned buffer.
fn render_into_method(file: &syn::File) -> &syn::ImplItemFn {
    file.items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Impl(item) => Some(item),
            _ => None,
        })
        .flat_map(|item| &item.items)
        .find_map(|item| {
            let syn::ImplItem::Fn(method) = item else {
                return None;
            };
            if method.sig.ident != "render_into" {
                return None;
            }
            Some(method)
        })
        .expect("the generated expansion must define render_into")
}

/// Extracts the output parameter from the generated `render_into` method.
fn render_into_output_parameter(file: &syn::File) -> &syn::Ident {
    let method = render_into_method(file);
    let mut inputs = method.sig.inputs.iter();
    assert!(matches!(inputs.next(), Some(syn::FnArg::Receiver(_))));
    inputs
        .next()
        .and_then(|input| match input {
            syn::FnArg::Typed(output) => match &*output.pat {
                syn::Pat::Ident(output) => Some(&output.ident),
                _ => None,
            },
            syn::FnArg::Receiver(_) => None,
        })
        .expect("render_into's output parameter must be an identifier pattern")
}

/// Restricts expression analysis to rendering, excluding `RedactedDisplay::fmt`.
fn render_into_expressions(file: &syn::File) -> GeneratedExpressions {
    block_expressions(&render_into_method(file).block)
}

/// Finds the generated `RedactedDisplay::fmt` implementation method.
fn redacted_display_fmt(file: &syn::File) -> &syn::ImplItemFn {
    file.items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Impl(item) => Some(item),
            _ => None,
        })
        .find(|item| {
            item.trait_
                .as_ref()
                .is_some_and(|(path, _)| path.segments.last().is_some_and(|segment| segment.ident == "RedactedDisplay"))
        })
        .and_then(|item| {
            item.items.iter().find_map(|item| {
                let syn::ImplItem::Fn(method) = item else {
                    return None;
                };
                (method.sig.ident == "fmt").then_some(method)
            })
        })
        .expect("the generated expansion must implement RedactedDisplay::fmt")
}

/// Checks whether a `write!` invocation formats the named local binding.
fn write_formats_binding(expression: &syn::ExprMacro, binding: &syn::Ident) -> bool {
    if expression.mac.path.segments.last().is_none_or(|segment| segment.ident != "write") {
        return false;
    }

    let Ok(arguments) = syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated.parse2(expression.mac.tokens.clone()) else {
        return false;
    };
    arguments.iter().nth(2).and_then(single_segment_path_ident) == Some(binding)
}

#[test]
fn struct_wide_unredacted_applies_to_optional_group() {
    let output = templated_paq_impl(
        &quote!(template = "/{a,b}", unredacted),
        quote!(
            struct Example {
                a: Option<String>,
                b: String,
            }
        ),
    );
    let file = syn::parse2::<syn::File>(output).unwrap();
    let render_expressions = render_into_expressions(&file);
    let fmt_expressions = block_expressions(&redacted_display_fmt(&file).block);
    let expressions = generated_expressions_from_file(&file);
    let escapes_inner_value = render_expressions
        .ifs
        .iter()
        .filter_map(|expression| {
            let syn::Expr::Let(binding) = &*expression.cond else {
                return None;
            };
            if !is_self_field(&binding.expr, "a") {
                return None;
            }
            let syn::Pat::TupleStruct(pattern) = &*binding.pat else {
                return None;
            };
            if pattern.path.segments.last().is_none_or(|segment| segment.ident != "Some") {
                return None;
            }
            let [syn::Pat::Ident(value)] = pattern.elems.iter().collect::<Vec<_>>().as_slice() else {
                return None;
            };
            Some((value.ident.clone(), &expression.then_branch))
        })
        .any(|(value, optional_branch)| {
            let optional_expressions = block_expressions(optional_branch);
            optional_expressions.calls.iter().any(|call| {
                call_name(call).is_some_and(|name| name == "escape_into")
                    && call.args.first().and_then(single_segment_path_ident) == Some(&value)
            })
        });
    let formats_inner_value = fmt_expressions
        .ifs
        .iter()
        .filter_map(|expression| {
            let syn::Expr::Let(binding) = &*expression.cond else {
                return None;
            };
            if !is_self_field(&binding.expr, "a") {
                return None;
            }
            let syn::Pat::TupleStruct(pattern) = &*binding.pat else {
                return None;
            };
            if pattern.path.segments.last().is_none_or(|segment| segment.ident != "Some") {
                return None;
            }
            let [syn::Pat::Ident(value)] = pattern.elems.iter().collect::<Vec<_>>().as_slice() else {
                return None;
            };
            Some((value.ident.clone(), &expression.then_branch))
        })
        .any(|(value, optional_branch)| {
            block_expressions(optional_branch)
                .macros
                .iter()
                .any(|expression| write_formats_binding(expression, &value))
        });
    assert!(
        escapes_inner_value,
        "render_into's optional field branch must escape the inner value"
    );
    assert!(
        formats_inner_value,
        "RedactedDisplay::fmt's optional field branch must format the inner value"
    );
    assert!(
        !expressions.redaction_bounds,
        "the unredacted container must not require a redaction bound"
    );
    assert!(
        !expressions.redaction_calls,
        "the unredacted container must not call RedactedDisplay::fmt"
    );
}

/// Reports whether a call targets `RedactedDisplay::fmt`, including qualified paths.
fn is_redacted_display_call(call: &syn::ExprCall) -> bool {
    let syn::Expr::Path(path) = &*call.func else {
        return false;
    };
    let mut segments = path.path.segments.iter().rev();
    segments.next().is_some_and(|segment| segment.ident == "fmt")
        && segments.next().is_some_and(|segment| segment.ident == "RedactedDisplay")
}

#[test]
fn derive_style_does_not_add_empty_template_attribute() {
    let output = templated_paq_impl(
        &quote!(),
        quote!(
            #[templated(template = "/fixed")]
            struct Example {}
        ),
    );
    assert!(diagnostics(output.clone()).is_empty());
    syn::parse2::<syn::File>(output).unwrap();
}

#[test]
fn optional_simple_group_omits_empty_prefix_tokens() {
    let output = templated_paq_impl(
        &quote!(template = "/{a,b}"),
        quote!(
            struct Example {
                a: Option<String>,
                b: String,
            }
        ),
    );
    let file = syn::parse2::<syn::File>(output).unwrap();
    let output_parameter = render_into_output_parameter(&file);
    let expressions = render_into_expressions(&file);
    assert!(
        expressions.ifs.iter().any(|expression| {
            let writes_comma = |block: &syn::Block| {
                let expressions = block_expressions(block);
                expressions.methods.iter().any(|call| {
                    call.method == "push_str"
                        && matches!(
                            &*call.receiver,
                            syn::Expr::Path(path)
                                if path.qself.is_none()
                                    && path.path.segments.len() == 1
                                    && path.path.segments[0].ident == *output_parameter
                        )
                        && matches!(
                            call.args.first(),
                            Some(syn::Expr::Lit(syn::ExprLit {
                                lit: syn::Lit::Str(value),
                                ..
                            })) if value.value() == ","
                        )
                })
            };
            if is_path_named(&expression.cond, "__first") {
                expression
                    .else_branch
                    .as_ref()
                    .is_some_and(|(_, branch)| matches!(&**branch, syn::Expr::Block(branch) if writes_comma(&branch.block)))
            } else if is_not_first(&expression.cond) {
                writes_comma(&expression.then_branch)
            } else {
                false
            }
        }),
        "the comma must be emitted only when another group value is present"
    );
}

#[cfg(test)]
fn diagnostics(tokens: TokenStream) -> Vec<String> {
    let mut messages = Vec::new();
    let mut iter = tokens.into_iter();
    while let Some(token) = iter.next() {
        match token {
            TokenTree::Ident(ident) if ident == "compile_error" => {
                assert!(matches!(iter.next(), Some(TokenTree::Punct(punct)) if punct.as_char() == '!'));
                let Some(TokenTree::Group(group)) = iter.next() else {
                    panic!("diagnostic must carry a message")
                };
                messages.push(syn::parse2::<syn::LitStr>(group.stream()).unwrap().value());
            }
            TokenTree::Group(group) => messages.extend(diagnostics(group.stream())),
            _ => {}
        }
    }
    messages
}

/// Returns the source range and syntax of the generated `escape_into` call.
fn escape_into_call(tokens: TokenStream) -> (std::ops::Range<usize>, ExprCall) {
    fn find(tokens: TokenStream) -> Option<ExprCall> {
        let tokens = tokens.into_iter().collect::<Vec<_>>();

        if let Some(ident_index) = tokens
            .iter()
            .position(|token| matches!(token, TokenTree::Ident(ident) if ident == "escape_into"))
        {
            let end = (ident_index..tokens.len())
                .find(|&index| matches!(&tokens[index], TokenTree::Punct(punct) if punct.as_char() == ';'))
                .expect("generated escape_into call must end with a semicolon");

            for start in 0..=ident_index {
                let call_tokens: TokenStream = tokens[start..=end].iter().cloned().collect();
                let Ok(Stmt::Expr(Expr::Call(call), Some(_))) = syn::parse2(call_tokens) else {
                    continue;
                };
                return Some(call);
            }
        }

        for token in tokens {
            if let TokenTree::Group(group) = token
                && let Some(range) = find(group.stream())
            {
                return Some(range);
            }
        }
        None
    }

    let call = find(tokens).expect("expansion must call escape_into");
    (call.span().byte_range(), call)
}

#[test]
fn generic_parameter_derives_report_exact_errors() {
    let input = quote!(
        struct Example<T>(T);
    );
    assert_eq!(
        diagnostics(uri_param_derive_impl(input.clone())),
        ["Escape cannot be derived for generic types"]
    );
    assert_eq!(diagnostics(raw_derive_impl(input)), ["Raw cannot be derived for generic types"]);
}

#[test]
fn template_field_errors_are_sorted() {
    let missing = templated_paq_impl(
        &quote!(template = "/{z}/{a}/{m}"),
        quote!(
            struct Example {}
        ),
    );
    assert_eq!(diagnostics(missing), ["Missing values in struct: [\"a\", \"m\", \"z\"]"]);
    let excess = templated_paq_impl(
        &quote!(template = "/"),
        quote!(
            struct Example {
                z: u32,
                a: u32,
                m: u32,
            }
        ),
    );
    assert_eq!(diagnostics(excess), ["Excess values in struct: [\"a\", \"m\", \"z\"]"]);
}

#[test]
fn missing_template_names_have_exact_lexical_order() {
    let missing = templated_paq_impl(
        &quote!(template = "/{l}/{k}/{j}/{i}/{h}/{g}/{f}/{e}/{d}/{c}/{b}/{a}"),
        quote!(
            struct Example {}
        ),
    );
    assert_eq!(
        diagnostics(missing),
        ["Missing values in struct: [\"a\", \"b\", \"c\", \"d\", \"e\", \"f\", \"g\", \"h\", \"i\", \"j\", \"k\", \"l\"]"]
    );
}

#[test]
fn preserves_unrelated_field_attributes() {
    let output = templated_paq_impl(
        &quote!(template = "/{a}"),
        quote!(
            #[derive(Clone)]
            struct Example {
                #[doc = "kept"]
                #[unredacted]
                a: String,
            }
        ),
    );
    let parsed: syn::File = syn::parse2(output).unwrap();
    let syn::Item::Struct(item) = &parsed.items[0] else {
        panic!("must retain the original struct")
    };
    let attrs = &item.fields.iter().next().unwrap().attrs;
    assert_eq!(attrs.len(), 1);
    assert!(attrs[0].path().is_ident("doc"));
}

#[test]
fn required_reference_and_optional_raw_receivers() {
    let output = templated_paq_impl(
        &quote!(template = "/{a}/{+b}"),
        quote!(
            struct Example {
                a: &str,
                b: Option<String>,
            }
        ),
    );
    let file = syn::parse2::<syn::File>(output).unwrap();
    let output_parameter = render_into_output_parameter(&file);
    let expressions = render_into_expressions(&file);
    let escape = expressions
        .calls
        .iter()
        .filter(|call| call_name(call).is_some_and(|name| name == "escape_into"))
        .collect::<Vec<_>>();
    assert!(escape.iter().any(|call| {
        matches!(
            call.args.first(),
            Some(Expr::Field(field))
                if matches!(&*field.base, Expr::Path(path) if path.path.is_ident("self"))
                    && matches!(&field.member, Member::Named(name) if name == "a")
        ) && call
            .args
            .get(1)
            .and_then(single_segment_path_ident)
            .is_some_and(|identifier| identifier == output_parameter)
    }));
    assert!(escape.iter().all(|call| {
        call.args
            .get(1)
            .and_then(single_segment_path_ident)
            .is_some_and(|identifier| identifier == output_parameter)
    }));
    let (binding, raw) = expressions
        .ifs
        .iter()
        .find_map(|expression| {
            let syn::Expr::Let(condition) = &*expression.cond else {
                return None;
            };
            if !is_self_field(&condition.expr, "b") {
                return None;
            }
            let syn::Pat::TupleStruct(pattern) = &*condition.pat else {
                return None;
            };
            if pattern.path.segments.last().is_none_or(|segment| segment.ident != "Some") {
                return None;
            }
            let [syn::Pat::Ident(binding)] = pattern.elems.iter().collect::<Vec<_>>().as_slice() else {
                return None;
            };
            let raw = block_expressions(&expression.then_branch)
                .calls
                .into_iter()
                .find(|call| call_name(call).is_some_and(|name| name == "raw_into"));
            raw.map(|raw| (binding.ident.clone(), raw))
        })
        .expect("the optional b branch must bind its value and render it raw");
    assert!(
        matches!(
            raw.args.first(),
            Some(Expr::Path(path)) if path.qself.is_none()
                && path.path.segments.len() == 1
                && path.path.segments[0].ident == binding
        ),
        "raw_into must receive the value bound by the self.b Some pattern"
    );
    let destination = raw
        .args
        .get(1)
        .and_then(single_segment_path_ident)
        .expect("raw_into must write to one generated output buffer identifier");
    assert_eq!(
        destination, output_parameter,
        "raw_into must write to the render_into output parameter"
    );
    assert!(escape.iter().all(|call| {
        !matches!(
            call.args.first(),
            Some(Expr::Reference(reference))
                if matches!(
                    &*reference.expr,
                    Expr::Field(field)
                        if matches!(&*field.base, Expr::Path(path) if path.path.is_ident("self"))
                            && matches!(&field.member, Member::Named(name) if name == "a")
                )
        )
    }));
}

#[test]
fn restricted_required_and_optional_fields_call_escape_on_the_inner_value() {
    let required = r"struct Example { a: String }";
    let required_output = templated_paq_impl(&quote!(template = "/{a}", unredacted), required.parse().unwrap());
    let required_start = required.find("String").unwrap();
    let (required_range, required_call) = escape_into_call(required_output);
    assert_eq!(required_range, required_start..required_start + "String".len());
    assert!(matches!(
        required_call.args.first(),
        Some(Expr::Reference(reference))
            if matches!(
                &*reference.expr,
                Expr::Field(field)
                    if matches!(&*field.base, Expr::Path(path) if path.path.is_ident("self"))
                        && matches!(&field.member, Member::Named(name) if name == "a")
            )
    ));

    let optional = r"struct Example { a: Option<String> }";
    let optional_output = templated_paq_impl(&quote!(template = "/{a}", unredacted), optional.parse().unwrap());
    let optional_start = optional.find("String").unwrap();
    let (optional_range, optional_call) = escape_into_call(optional_output);
    assert_eq!(optional_range, optional_start..optional_start + "String".len());
    assert!(matches!(
        optional_call.args.first(),
        Some(Expr::Path(path)) if path.qself.is_none() && path.path.segments.len() == 1
    ));
}

#[test]
fn unredacted_container_applies_to_every_field() {
    for ty in [quote!(String), quote!(Option<String>)] {
        let output = templated_paq_impl(
            &quote!(template = "/{a,b}", unredacted),
            quote!(struct Example { a: #ty, b: Option<String> }),
        )
        .to_string();
        assert!(!output.contains("RedactedDisplay :: fmt"), "{output}");
        assert!(output.contains("write !"), "{output}");
    }
}

#[test]
fn rejects_stray_close_and_reports_parameter_label() {
    let output = templated_paq_impl(
        &quote!(template = "/literal}"),
        quote!(
            struct Example {}
        ),
    );
    assert!(!diagnostics(output).is_empty());
    let output = templated_paq_impl(
        &quote!(template = "/{?a,1}"),
        quote!(
            struct Example {}
        ),
    );
    let messages = diagnostics(output);
    assert!(messages.iter().any(|message| message.contains("parameter name")), "{messages:?}");
}
