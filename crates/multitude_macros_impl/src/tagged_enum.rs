// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Generates local enum representations that capture and replay Serde input.

use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{DataEnum, DeriveInput, Fields, Generics, Ident, Lifetime, Path};

use crate::{
    BufferedEnumRepresentation, ContainerAttrs, DeriveTarget, InternalNames, VariantInfo, construct_custom_variant, custom_seed_definition,
    custom_variant_seed_definition, default_expr, field_seed, fields_info, named_visitor, target_impl, tuple_visitor, unit_visitor,
    variant_enum, variants_info,
};

/// Generates the selected variant decoder and the statements that prepare its payload.
fn tagged_variant_decode(
    input: &DeriveInput,
    info: &VariantInfo<'_>,
    index: usize,
    container: &ContainerAttrs,
    root: &Path,
    target: DeriveTarget,
    de: &Lifetime,
    arena: &Lifetime,
    bounded: &Generics,
    helper: &Generics,
    visitor: &Ident,
    names: &InternalNames,
    internally_tagged: bool,
    adjacent_content: Option<&str>,
    untagged: bool,
) -> syn::Result<(TokenStream2, TokenStream2)> {
    let serde = &names.serde;
    let enum_name = &input.ident;
    let variant = &info.variant.ident;
    let fields = fields_info(&info.variant.fields, info.attrs.rename_all.or(container.rename_all_fields))?;
    let mut definitions = TokenStream2::new();
    let custom_variant_seed = custom_variant_seed_definition(input, info, index, root, target, de, arena, bounded, helper, visitor, names);
    let has_unit_payload = matches!(info.variant.fields, Fields::Unit)
        || matches!(
            &info.variant.fields,
            Fields::Unnamed(fields_decl) if fields_decl.unnamed.len() == 1 && fields[0].attrs.skip
        );

    // The adjacent path supplies a deserializer for present and absent content
    // alike. The internal-unit path instead inspects raw captured content.
    let (prepare_payload, payload) = if let Some(content) = adjacent_content {
        if has_unit_payload {
            (
                quote! {
                    let __payload = __payload
                        .unwrap_or(#root::LocalTaggedContent::Unit)
                        .into_deserializer::<__D::Error>();
                },
                quote!(__payload),
            )
        } else {
            (
                quote! {
                    let __payload = match __payload {
                        ::core::option::Option::Some(__payload) => {
                            __payload.into_deserializer::<__D::Error>()
                        }
                        ::core::option::Option::None => {
                            #root::LocalTaggedContent::missing_field_deserializer::<__D::Error>(#content)
                        }
                    };
                },
                quote!(__payload),
            )
        }
    } else if internally_tagged && has_unit_payload && custom_variant_seed.is_none() {
        (TokenStream2::new(), quote!(__payload))
    } else {
        (TokenStream2::new(), quote!(__payload.into_deserializer::<__D::Error>()))
    };

    let decode = if let Some((definition, _)) = custom_variant_seed {
        definitions.extend(definition);
        let seed_name = format_ident!("{visitor}Variant{index}Seed");
        let seed = quote!(#seed_name { arena, marker: ::core::marker::PhantomData });
        let construction = construct_custom_variant(enum_name, variant, &info.variant.fields);
        quote! {{
            let __value = #serde::de::DeserializeSeed::deserialize(
                #seed,
                #payload,
            )?;
            ::core::result::Result::Ok({ #construction })
        }}
    } else {
        match &info.variant.fields {
            Fields::Unit if internally_tagged => {
                let deny_unknown = container.deny_unknown_fields;
                quote! {
                    #root::LocalTaggedContent::into_internally_tagged_unit::<__D::Error>(
                        #payload,
                        #deny_unknown,
                    )?;
                    ::core::result::Result::Ok(#enum_name::#variant)
                }
            }
            Fields::Unit => {
                let payload_visitor = format_ident!("__MultitudeVisitorFor{enum_name}Variant{index}");
                definitions.extend(unit_visitor(
                    input,
                    quote!(#enum_name::#variant),
                    container,
                    root,
                    target,
                    de,
                    arena,
                    bounded,
                    helper,
                    &payload_visitor,
                    names,
                    untagged,
                ));
                quote! {
                    #serde::Deserializer::deserialize_unit_struct(
                        #payload,
                        stringify!(#variant),
                        #payload_visitor { arena, marker: ::core::marker::PhantomData },
                    )
                }
            }
            Fields::Unnamed(fields_decl) if fields_decl.unnamed.len() == 1 && fields[0].attrs.skip => {
                let default = default_expr(&fields[0], quote!(__D::Error), names);
                if internally_tagged {
                    let deny_unknown = container.deny_unknown_fields;
                    quote! {
                        #root::LocalTaggedContent::into_internally_tagged_unit::<__D::Error>(
                            #payload,
                            #deny_unknown,
                        )?;
                        ::core::result::Result::Ok(#enum_name::#variant(#default))
                    }
                } else {
                    let payload_visitor = format_ident!("__MultitudeVisitorFor{enum_name}Variant{index}");
                    definitions.extend(unit_visitor(
                        input,
                        quote!(#enum_name::#variant(#default)),
                        container,
                        root,
                        target,
                        de,
                        arena,
                        bounded,
                        helper,
                        &payload_visitor,
                        names,
                        untagged,
                    ));
                    quote! {
                        #serde::Deserializer::deserialize_unit_struct(
                            #payload,
                            stringify!(#variant),
                            #payload_visitor { arena, marker: ::core::marker::PhantomData },
                        )
                    }
                }
            }
            Fields::Unnamed(fields_decl) if fields_decl.unnamed.len() == 1 => {
                let seed_owner = format_ident!("{visitor}Variant{index}");
                if let Some(definition) =
                    custom_seed_definition(input, &fields[0], 0, root, target, de, arena, bounded, helper, &seed_owner, names)
                {
                    definitions.extend(definition);
                }
                let value_seed = field_seed(&fields[0], root, &seed_owner, 0, quote!(arena), names);
                quote! {
                    let __value = #serde::de::DeserializeSeed::deserialize(
                        #value_seed,
                        #payload,
                    )?;
                    ::core::result::Result::Ok(#enum_name::#variant(__value))
                }
            }
            Fields::Unnamed(_) => {
                let payload_visitor = format_ident!("__MultitudeVisitorFor{enum_name}Variant{index}");
                definitions.extend(tuple_visitor(
                    input,
                    &fields,
                    quote!(#enum_name::#variant),
                    container,
                    root,
                    target,
                    de,
                    arena,
                    bounded,
                    helper,
                    &payload_visitor,
                    names,
                ));
                let active_len = fields.iter().filter(|field| !field.attrs.skip).count();
                quote! {
                    #serde::Deserializer::deserialize_tuple_struct(
                        #payload,
                        stringify!(#variant),
                        #active_len,
                        #payload_visitor { arena, marker: ::core::marker::PhantomData },
                    )
                }
            }
            Fields::Named(_) => {
                let payload_visitor = format_ident!("__MultitudeVisitorFor{enum_name}Variant{index}");
                let field_key = format_ident!("__MultitudeFieldFor{enum_name}Variant{index}");
                definitions.extend(named_visitor(
                    input,
                    &fields,
                    quote!(#enum_name::#variant),
                    container,
                    root,
                    target,
                    de,
                    arena,
                    bounded,
                    helper,
                    &payload_visitor,
                    &field_key,
                    names,
                )?);
                #[expect(
                    clippy::if_not_else,
                    reason = "internally and adjacently tagged enums share the struct path; untagged is the exceptional map path"
                )]
                if !untagged {
                    let field_names = super::accepted_field_names(&fields);
                    quote! {
                        #serde::Deserializer::deserialize_struct(
                            #payload,
                            stringify!(#variant),
                            &[#(#field_names),*],
                            #payload_visitor { arena, marker: ::core::marker::PhantomData },
                        )
                    }
                } else {
                    quote! {
                        #serde::Deserializer::deserialize_map(
                            #payload,
                            #payload_visitor { arena, marker: ::core::marker::PhantomData },
                        )
                    }
                }
            }
        }
    };
    Ok((definitions, quote! {{ #prepare_payload #decode }}))
}

/// Generates local internally tagged, adjacently tagged, and untagged enum decoding.
pub(super) fn local_tagged_enum_tokens(
    input: &DeriveInput,
    data: &DataEnum,
    representation: BufferedEnumRepresentation<'_>,
    root: &Path,
    target: DeriveTarget,
    de: &Lifetime,
    arena: &Lifetime,
    bounded: &Generics,
    helper: &Generics,
    visitor: Ident,
    container: &ContainerAttrs,
    names: &InternalNames,
) -> syn::Result<TokenStream2> {
    let serde = &names.serde;
    let enum_name = &input.ident;
    let deserialization_name = container.rename.clone().unwrap_or_else(|| enum_name.to_string());
    // The enum-wide validation above already parsed every variant with this same
    // container rename rule, so this repeat cannot produce an error for the
    // unchanged input and rename rule.
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The preceding enum-wide field scan already validates every variant attribute with this rename rule")]
    let infos = variants_info(data, container.rename_all)?;
    let (internally_tagged, adjacent_content, untagged) = match representation {
        BufferedEnumRepresentation::Internal { .. } => (true, None, false),
        BufferedEnumRepresentation::Adjacent { content, .. } => (false, Some(content), false),
        BufferedEnumRepresentation::Untagged => (false, None, true),
    };
    let active: Vec<_> = infos.iter().enumerate().filter(|(_, info)| !info.attrs.skip).collect();
    let mut payload_definitions = TokenStream2::new();
    let mut representation_tokens = Vec::new();

    let variant_key = format_ident!("__MultitudeVariantFor{enum_name}");
    for (active_index, (index, info)) in active.iter().copied().enumerate() {
        let (definitions, decode) = tagged_variant_decode(
            input,
            info,
            index,
            container,
            root,
            target,
            de,
            arena,
            bounded,
            helper,
            &visitor,
            names,
            internally_tagged,
            adjacent_content,
            untagged,
        )?;
        payload_definitions.extend(definitions);
        if untagged {
            let captured = if active_index + 1 == active.len() {
                quote!(__captured)
            } else {
                quote!(__captured.clone())
            };
            representation_tokens.push(quote! {
                match (|| -> ::core::result::Result<Self, __D::Error> {
                    let __payload = #captured;
                    #decode
                })() {
                    ::core::result::Result::Ok(__value) => return ::core::result::Result::Ok(__value),
                    ::core::result::Result::Err(_) => {}
                }
            });
        } else {
            let variant_key_arm = format_ident!("Variant{index}");
            representation_tokens.push(quote! {
                #variant_key::#variant_key_arm => {
                    #decode
                }
            });
        }
    }

    let (variant_definition, deserialize) = match representation {
        BufferedEnumRepresentation::Untagged => {
            let expectation = container.expecting.as_deref().unwrap_or("data did not match any enum variant");
            (
                TokenStream2::new(),
                quote! {
                    let __captured = #root::LocalTaggedContent::deserialize(deserializer)?;
                    #(#representation_tokens)*
                    ::core::result::Result::Err(<__D::Error as #serde::de::Error>::custom(#expectation))
                },
            )
        }
        BufferedEnumRepresentation::Adjacent { tag, content } => {
            let deny_unknown = container.deny_unknown_fields;
            (
                variant_enum(&variant_key, &infos, names)?,
                quote! {
                    let __captured = #root::LocalTaggedContent::deserialize_struct(
                        deserializer,
                        #deserialization_name,
                        &[#tag, #content],
                    )?;
                    let (__tag, __payload) =
                        __captured.into_adjacently_tagged::<__D::Error>(#tag, #content, #deny_unknown)?;
                    let __variant = <#variant_key as #serde::Deserialize<#de>>::deserialize(
                        __tag.into_deserializer::<__D::Error>(),
                    )?;
                    match __variant {
                        #(#representation_tokens,)*
                    }
                },
            )
        }
        BufferedEnumRepresentation::Internal { tag } => (
            variant_enum(&variant_key, &infos, names)?,
            quote! {
                let __captured = #root::LocalTaggedContent::deserialize_struct(
                    deserializer,
                    #deserialization_name,
                    &[#tag],
                )?;
                let (__tag, __payload) = __captured.into_internally_tagged::<__D::Error>(#tag)?;
                let __variant = <#variant_key as #serde::Deserialize<#de>>::deserialize(
                    __tag.into_deserializer::<__D::Error>(),
                )?;
                match __variant {
                    #(#representation_tokens,)*
                }
            },
        ),
    };
    let implementation = target_impl(input, root, target, de, bounded, deserialize, names);
    Ok(quote! {
        use #root::__private::serde as #serde;
        #variant_definition
        #payload_definitions
        #implementation
    })
}

#[cfg(test)]
mod tests {
    use quote::quote;
    use syn::parse_quote;

    #[test]
    fn adjacent_enum_reports_duplicate_variant_names() {
        let output = crate::derive_local_deserialize_in(
            quote! {
                #[serde(tag = "kind", content = "data")]
                enum Input {
                    #[serde(alias = "Second")]
                    First,
                    Second,
                }
            },
            &parse_quote!(::multitude::de),
        );

        assert!(output.to_string().contains("duplicate deserialization variant name or alias"));
    }
}
