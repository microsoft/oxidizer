// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Code generation for the `CsvEncode` derive.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{DeriveInput, Error, Path, Result};

use crate::attrs::{FieldAttrs, parse_container_attrs, parse_field_attrs};
use crate::shared::{ClaimedNames, FieldAccess, claim_csv_name, extract_fields, method_param};

pub(super) fn expand_encode(input: &DeriveInput, root: &Path) -> Result<TokenStream2> {
    let struct_name = &input.ident;

    let struct_fields = extract_fields(input)?;

    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let visitor_ty = method_param(&input.generics, "__V");

    let container = parse_container_attrs(&input.attrs)?;

    let mut csv_index: usize = 0;
    let mut field_names: Vec<String> = Vec::new();
    let mut claimed_names = ClaimedNames::new();
    let mut encode_stmts: Vec<TokenStream2> = Vec::new();

    for (pos, field) in struct_fields.fields().iter().enumerate() {
        let attrs = parse_field_attrs(&field.attrs)?;
        let FieldAttrs::Column(column) = attrs else {
            continue;
        };

        if let Some(alias) = column.aliases.first() {
            return Err(Error::new(
                alias.span,
                format!(
                    "`alias = \"{}\"` applies to decoding only, because a column is \
                     encoded under a single name; use `rename` to choose it",
                    alias.name
                ),
            ));
        }

        let field_ty = &field.ty;
        let access = FieldAccess::from_field(field, pos);
        let ident_str = access.ident_str();
        let csv_name = column.rename.unwrap_or_else(|| container.default_name(&ident_str));

        let idx = csv_index;
        let name = &csv_name;
        csv_index += 1;
        claim_csv_name(&mut claimed_names, &csv_name, &ident_str, field)?;
        field_names.push(csv_name.clone());

        let member = access.member_tokens();
        let field_access = quote! { self.#member };

        let stmt = if let Some(format_fn) = &column.format_with {
            quote! {
                {
                    let __encoded = #format_fn(&#field_access);
                    __visitor.visit_field(
                        #idx,
                        #name,
                        ::core::convert::AsRef::<[::core::primitive::u8]>::as_ref(&__encoded),
                    )?;
                }
            }
        } else {
            quote! {
                <#field_ty as #root::encoding::EncodeField>::encode_to(
                    &#field_access,
                    #idx,
                    #name,
                    __visitor,
                )?;
            }
        };

        encode_stmts.push(stmt);
    }

    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #root::encoding::CsvEncode
            for #struct_name #ty_generics
        #where_clause
        {
            fn csv_encode<#visitor_ty: #root::encoding::EncodeVisitor + ?::core::marker::Sized>(
                &self,
                __visitor: &mut #visitor_ty,
            ) -> ::core::result::Result<(), #root::Error> {
                #(#encode_stmts)*
                ::core::result::Result::Ok(())
            }

            #[inline]
            fn field_names() -> &'static [&'static ::core::primitive::str] {
                &[#(#field_names),*]
            }
        }
    })
}
