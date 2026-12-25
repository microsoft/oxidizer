// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Helpers shared by the decode and encode expansions.

use std::collections::BTreeMap;

use proc_macro2::Span;
use syn::ext::IdentExt as _;
use syn::punctuated::Punctuated;
use syn::token::Comma;
use syn::visit_mut::VisitMut;
use syn::{Data, DeriveInput, Error, Field, Fields, Lifetime, Result, Type, TypeParam, WhereClause};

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
/// Two fields resolving to the same name produce a header row with a repeated
/// column. Nothing can read that file back — `coseva`'s typed decoding rejects
/// a field that matches two header columns with `ErrorKind::Decode` — so the
/// round trip cannot close. Both names are known at expansion time, which makes
/// this a compile error rather than a run-time failure in a different process.
///
/// Claim every column name before any alias, so that a collision between the
/// two is reported at the alias by [`claim_csv_alias`].
pub(super) fn claim_csv_name(claimed: &mut ClaimedNames, csv_name: &str, ident_str: &str, field: &Field) -> Result<()> {
    if let Some(first) = claimed.get(csv_name) {
        return Err(Error::new_spanned(
            field,
            format!(
                "the CSV name `{csv_name}` is already used by field `{}`, so the \
                 generated header would repeat a column and could not be read back; \
                 give one of them a distinct `#[csv(rename = \"...\")]`",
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

/// Records one of a field's decode aliases, rejecting a collision with any
/// column name or with another alias.
///
/// Decoding binds a field to every header column matching its name or one of
/// its aliases, and rejects a field that matches two columns with
/// `ErrorKind::Decode`. An alias shared with another field therefore either
/// binds both fields to one column, or makes the header `CsvEncode` writes for
/// the type unreadable, so it is a compile error.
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
    SubstLifetimes::new(from, to).visit_type_param_mut(param);
}

pub(super) fn subst_lts_in_type(ty: &Type, from: &[Lifetime], to: &Lifetime) -> Type {
    let mut ty = ty.clone();
    SubstLifetimes::new(from, to).visit_type_mut(&mut ty);
    ty
}

pub(super) fn subst_lts_in_where_clause(clause: &WhereClause, from: &[Lifetime], to: &Lifetime) -> WhereClause {
    let mut clause = clause.clone();
    SubstLifetimes::new(from, to).visit_where_clause_mut(&mut clause);
    clause
}

pub(super) fn field_ident_str(field: &Field, positional_index: usize, is_tuple: bool) -> String {
    if is_tuple {
        positional_index.to_string()
    } else {
        field
            .ident
            .as_ref()
            .map_or_else(|| positional_index.to_string(), |ident| ident.unraw().to_string())
    }
}

/// Extract the field list from a named or tuple struct, rejecting enums and
/// unit structs. The boolean reports whether the struct is a tuple struct.
pub(super) fn extract_fields(input: &DeriveInput) -> Result<(&Punctuated<Field, Comma>, bool)> {
    match &input.data {
        Data::Struct(s) => match &s.fields {
            Fields::Named(n) => Ok((&n.named, false)),
            Fields::Unnamed(u) => Ok((&u.unnamed, true)),
            Fields::Unit => Err(Error::new_spanned(input, "CsvDecode/CsvEncode cannot be derived for unit structs")),
        },
        Data::Enum(_) => Err(Error::new_spanned(input, "CsvDecode/CsvEncode cannot be derived for enums")),
        Data::Union(_) => Err(Error::new_spanned(input, "CsvDecode/CsvEncode cannot be derived for unions")),
    }
}
