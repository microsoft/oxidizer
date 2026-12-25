// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event parser contracts.

use observed_macros_impl::{derive_enrichment, event};
use quote::quote;
use syn::visit::Visit as _;

#[derive(Default)]
/// Records `Arc::from` calls made in optional-value branches.
struct OptionalArcCalls {
    branches: Vec<String>,
    /// Pairs of `(enclosing Some binding, bare identifier argument if any)`; equality proves the constructor copies the bound value rather than substituting a literal.
    calls: Vec<(String, Option<String>)>,
    current_binding: Option<String>,
}

impl OptionalArcCalls {
    /// Visits a branch while recording its optional-value binding.
    fn visit_optional_branch(&mut self, binding: String, block: &syn::Block) {
        self.branches.push(binding.clone());
        let previous = self.current_binding.replace(binding);
        self.visit_block(block);
        self.current_binding = previous;
    }
}

impl<'ast> syn::visit::Visit<'ast> for OptionalArcCalls {
    fn visit_expr_call(&mut self, i: &'ast syn::ExprCall) {
        if is_arc_from_call(i)
            && let Some(binding) = self.current_binding.clone()
        {
            let argument = i.args.first().and_then(|argument| {
                let syn::Expr::Path(path) = argument else {
                    return None;
                };
                (path.qself.is_none() && path.path.segments.len() == 1).then(|| path.path.segments[0].ident.to_string())
            });
            self.calls.push((binding, argument));
        }
        syn::visit::visit_expr_call(self, i);
    }

    fn visit_expr_if(&mut self, i: &'ast syn::ExprIf) {
        let previous = self.current_binding.clone();
        self.visit_expr(&i.cond);
        if let Some(binding) = optional_binding(&i.cond) {
            self.visit_optional_branch(binding, &i.then_branch);
        } else {
            self.visit_block(&i.then_branch);
        }
        self.current_binding = previous;
        if let Some((_, branch)) = &i.else_branch {
            self.visit_expr(branch);
        }
    }

    fn visit_expr_match(&mut self, i: &'ast syn::ExprMatch) {
        self.visit_expr(&i.expr);
        if !is_self_field(&i.expr, "value") {
            for arm in &i.arms {
                self.visit_arm(arm);
            }
            return;
        }

        let previous = self.current_binding.clone();
        for arm in &i.arms {
            if let Some(binding) = optional_pattern_binding(&arm.pat) {
                self.branches.push(binding.clone());
                let previous = self.current_binding.replace(binding);
                self.visit_expr(&arm.body);
                self.current_binding = previous;
            } else {
                self.visit_arm(arm);
            }
        }
        self.current_binding = previous;
    }
}

/// Reports whether the callee path ends in `Arc::from`.
fn is_arc_from_call(call: &syn::ExprCall) -> bool {
    let syn::Expr::Path(path) = &*call.func else {
        return false;
    };
    if path.qself.is_some() {
        return false;
    }
    let mut segments = path.path.segments.iter().rev();
    segments.next().is_some_and(|segment| segment.ident == "from") && segments.next().is_some_and(|segment| segment.ident == "Arc")
}

/// Extracts the binding from an optional branch on `self.value`.
fn optional_binding(condition: &syn::Expr) -> Option<String> {
    let syn::Expr::Let(binding) = condition else {
        return None;
    };
    is_self_field(&binding.expr, "value").then(|| optional_pattern_binding(&binding.pat))?
}

/// Extracts the identifier bound by a `Some` tuple pattern.
fn optional_pattern_binding(pattern: &syn::Pat) -> Option<String> {
    let syn::Pat::TupleStruct(pattern) = pattern else {
        return None;
    };
    if pattern.path.segments.last().is_none_or(|segment| segment.ident != "Some") {
        return None;
    }
    let syn::Pat::Ident(binding) = pattern.elems.first()? else {
        return None;
    };
    Some(binding.ident.to_string())
}

/// Reports whether an expression reads a named field from `self`.
fn is_self_field(value: &syn::Expr, name: &str) -> bool {
    let syn::Expr::Field(field) = value else {
        return false;
    };
    matches!(
        &*field.base,
        syn::Expr::Path(path)
            if path.qself.is_none()
                && path.path.is_ident("self")
    ) && matches!(&field.member, syn::Member::Named(member) if member == name)
}

#[test]
fn optional_borrowed_enrichment_copies_the_pointee() {
    let output = derive_enrichment(quote!(
        struct Optional<'a> {
            #[unredacted]
            #[if_none(drop)]
            value: Option<&'a str>,
        }
    ))
    .unwrap();
    let parsed: syn::File = syn::parse2(output).unwrap();
    let mut calls = OptionalArcCalls::default();
    calls.visit_file(&parsed);
    assert!(
        !calls.branches.is_empty(),
        "the expansion must bind the optional field's inner value"
    );
    assert!(
        calls.calls.iter().any(|(binding, argument)| argument.as_ref() == Some(binding)),
        "the optional branch must copy its bound inner value into owned storage"
    );
}

#[test]
fn named_options_require_string_values() {
    for attr in [
        quote!(#[info(name = 42)]),
        quote!(#[counter(name = 42)]),
        quote!(#[counter(unit = 42)]),
        quote!(#[counter(desc = 42)]),
    ] {
        let error = event(quote!("sample"), quote!(#attr struct Sample {})).unwrap_err();
        assert_eq!(error.to_string(), "expected string literal");
    }
    let error = derive_enrichment(quote!(
        struct Sample {
            #[dimension(metric = 42)]
            value: u32,
        }
    ))
    .unwrap_err();
    assert_eq!(error.to_string(), "expected string literal");
}

#[test]
fn bare_counter_has_no_explicit_description_or_unit() {
    let bare = event(
        quote!("sample"),
        quote!(
            #[counter]
            struct Sample {}
        ),
    )
    .unwrap();
    let explicit = event(
        quote!("sample"),
        quote!(
            #[counter()]
            struct Sample {}
        ),
    )
    .unwrap();
    assert_eq!(bare.to_string(), explicit.to_string());
}
