// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Helpers shared by the decode and encode expansions.

use std::borrow::Cow;
use std::collections::BTreeMap;

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::ext::IdentExt as _;
use syn::punctuated::Punctuated;
use syn::token::Comma;
use syn::visit_mut::VisitMut;
use syn::{Data, DeriveInput, Error, Field, Fields, GenericParam, Generics, Ident, Index, Lifetime, Result, Type, TypeParam, WhereClause};

/// Method parameters cannot reuse the names of the enclosing impl's type or const parameters.
pub(super) fn method_param(generics: &Generics, base: &str) -> Ident {
    let mut name = base.to_owned();
    while generics.params.iter().any(|param| match param {
        GenericParam::Type(ty) => ty.ident.unraw() == name,
        GenericParam::Const(value) => value.ident.unraw() == name,
        GenericParam::Lifetime(_) => false,
    }) {
        name.push('_');
    }
    Ident::new(&name, Span::mixed_site())
}

/// The field that claimed a CSV name, and whether it claimed it as an alias
/// rather than as its column name.
pub(super) struct NameOwner {
    field: String,
    alias: bool,
}

/// Every CSV name claimed so far, by column name or by alias.
pub(super) type ClaimedNames = BTreeMap<String, NameOwner>;

/// Records one field's resolved CSV name, rejecting a collision.
///
/// The derive rejects two fields claiming one name at expansion time. The
/// converse, two input columns matching one field, is a run-time error
/// (`ErrorKind::DuplicateHeader`).
///
/// Claim every column name before any alias, so that a collision between the
/// two is reported at the alias by [`claim_csv_alias`].
pub(super) fn claim_csv_name(claimed: &mut ClaimedNames, csv_name: &str, ident_str: &str, field: &Field) -> Result<()> {
    if let Some(first) = claimed.get(csv_name) {
        return Err(Error::new_spanned(
            field,
            format!(
                "the CSV name `{csv_name}` is already used by field `{}`, making \
                 typed header matching ambiguous; give one of them a distinct \
                 `#[csv(rename = \"...\")]`",
                first.field
            ),
        ));
    }
    claimed.insert(
        csv_name.to_owned(),
        NameOwner {
            field: ident_str.to_owned(),
            alias: false,
        },
    );
    Ok(())
}

/// Records a field's decode alias, rejecting name or alias collisions.
///
/// Collisions with a column name or another alias are compile errors. At run
/// time, two input columns matching the same field through its name or aliases
/// produce `ErrorKind::DuplicateHeader`.
pub(super) fn claim_csv_alias(claimed: &mut ClaimedNames, alias: &str, ident_str: &str, span: Span) -> Result<()> {
    if let Some(owner) = claimed.get(alias) {
        let message = if owner.field == ident_str {
            format!("the alias `{alias}` repeats the CSV name of field `{ident_str}`; remove it")
        } else {
            let (role, fix) = if owner.alias {
                ("an alias of", "keep it on one field only")
            } else {
                ("the CSV name of", "remove the alias")
            };
            format!(
                "the alias `{alias}` of field `{ident_str}` is already {role} field `{}`, so \
                 a column named `{alias}` would bind to both fields; {fix}",
                owner.field
            )
        };
        return Err(Error::new(span, message));
    }
    claimed.insert(
        alias.to_owned(),
        NameOwner {
            field: ident_str.to_owned(),
            alias: true,
        },
    );
    Ok(())
}

/// Replaces every lifetime in `from` with `to`.
///
/// A derive that erases the input's lifetime parameters has to rewrite every
/// one of them, not just the first: the generated implementation declares only
/// its own row lifetime, so any struct lifetime left behind names nothing.
/// Lifetimes bound by a higher-ranked predicate are not in `from`, so they are
/// left alone.
struct SubstLifetimes<'a> {
    from: &'a [Lifetime],
    to: &'a Lifetime,
}

impl<'a> SubstLifetimes<'a> {
    const fn new(from: &'a [Lifetime], to: &'a Lifetime) -> Self {
        Self { from, to }
    }
}

impl VisitMut for SubstLifetimes<'_> {
    fn visit_lifetime_mut(&mut self, i: &mut Lifetime) {
        if self.from.iter().any(|lifetime| lifetime.ident == i.ident) {
            *i = self.to.clone();
        }
    }
}

pub(super) fn subst_lts_in_type_param(param: &mut TypeParam, from: &[Lifetime], to: &Lifetime) {
    if !from.is_empty() {
        SubstLifetimes::new(from, to).visit_type_param_mut(param);
    }
}

pub(super) fn subst_lts_in_type<'a>(ty: &'a Type, from: &[Lifetime], to: &Lifetime) -> Cow<'a, Type> {
    if from.is_empty() {
        return Cow::Borrowed(ty);
    }
    let mut ty = ty.clone();
    SubstLifetimes::new(from, to).visit_type_mut(&mut ty);
    Cow::Owned(ty)
}

pub(super) fn subst_lts_in_where_clause<'a>(clause: &'a WhereClause, from: &[Lifetime], to: &Lifetime) -> Cow<'a, WhereClause> {
    if from.is_empty() {
        return Cow::Borrowed(clause);
    }
    let mut clause = clause.clone();
    SubstLifetimes::new(from, to).visit_where_clause_mut(&mut clause);
    Cow::Owned(clause)
}

/// Member access and CSV identifier derived once from a [`syn::Field`].
pub(super) enum FieldAccess<'a> {
    Named(&'a Ident),
    Positional(Index),
}

impl<'a> FieldAccess<'a> {
    pub(super) fn from_field(field: &'a Field, positional_index: usize) -> Self {
        match &field.ident {
            Some(ident) => Self::Named(ident),
            None => Self::Positional(Index::from(positional_index)),
        }
    }

    pub(super) fn ident_str(&self) -> String {
        match self {
            Self::Named(ident) => ident.unraw().to_string(),
            Self::Positional(index) => index.index.to_string(),
        }
    }

    pub(super) fn member_tokens(&self) -> TokenStream2 {
        match self {
            Self::Named(ident) => quote! { #ident },
            Self::Positional(index) => quote! { #index },
        }
    }
}

/// Named or tuple struct fields extracted from a [`DeriveInput`].
pub(super) enum StructFields<'a> {
    Named(&'a Punctuated<Field, Comma>),
    Tuple(&'a Punctuated<Field, Comma>),
}

impl<'a> StructFields<'a> {
    pub(super) const fn fields(&self) -> &'a Punctuated<Field, Comma> {
        match self {
            Self::Named(fields) | Self::Tuple(fields) => fields,
        }
    }
}

/// Extracts named or tuple fields from a struct derive input.
///
/// Rejects enums, unions, and unit structs, which are not supported by
/// `CsvDecode` or `CsvEncode`.
pub(super) fn extract_fields(input: &DeriveInput) -> Result<StructFields<'_>> {
    match &input.data {
        Data::Struct(s) => match &s.fields {
            Fields::Named(n) => Ok(StructFields::Named(&n.named)),
            Fields::Unnamed(u) => Ok(StructFields::Tuple(&u.unnamed)),
            Fields::Unit => Err(Error::new_spanned(input, "CsvDecode/CsvEncode cannot be derived for unit structs")),
        },
        Data::Enum(_) => Err(Error::new_spanned(input, "CsvDecode/CsvEncode cannot be derived for enums")),
        Data::Union(_) => Err(Error::new_spanned(input, "CsvDecode/CsvEncode cannot be derived for unions")),
    }
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    #[test]
    fn subst_lts_in_type_param_rewrites_lifetime_bounds() {
        let mut param: TypeParam = parse_quote!(T: 'a + Clone);
        let to: Lifetime = parse_quote!('csv);
        subst_lts_in_type_param(&mut param, &[], &to);
        assert_eq!(quote!(#param).to_string(), "T : 'a + Clone");
        let from: [Lifetime; 1] = [parse_quote!('a)];
        subst_lts_in_type_param(&mut param, &from, &to);
        assert_eq!(quote!(#param).to_string(), "T : 'csv + Clone");
    }
}
