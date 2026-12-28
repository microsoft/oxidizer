// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage for local buffered enum representations.

use multitude_macros_impl::{derive_deserialize_in, derive_local_deserialize_in};
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::{File, parse_quote};

fn local_expansion(source: &str) -> TokenStream {
    let output = derive_local_deserialize_in(
        source.parse().expect("test source must parse as tokens"),
        &parse_quote!(::multitude::de),
    );
    syn::parse2::<File>(output.clone()).expect("macro output must parse as a Rust file");
    output
}

fn assert_contains(output: &TokenStream, expected: impl ToTokens) {
    let expected = expected.into_token_stream();
    assert!(output.to_string().contains(&expected.to_string()), "missing {expected} in {output}");
}

fn assert_occurrences(output: &TokenStream, expected: impl ToTokens, count: usize) {
    let expected = expected.into_token_stream().to_string();
    let actual = output.to_string().matches(&expected).count();
    assert_eq!(actual, count, "expected {expected} to occur {count} times in {output}");
}

#[test]
fn local_internal_enum_generates_unit_and_named_payload_decoders() {
    let output = local_expansion(
        r#"
        #[serde(
            rename = "WireInput",
            rename_all = "snake_case",
            rename_all_fields = "kebab-case",
            tag = "kind",
            deny_unknown_fields
        )]
        enum Input {
            #[serde(alias = "legacy_unit")]
            UnitVariant,
            #[serde(rename = "record", alias = "legacy_record")]
            RecordVariant {
                #[serde(alias = "old_value")]
                named_value: u64,
            },
            #[serde(deserialize_with = "decode_custom_unit")]
            CustomUnit,
            #[serde(skip)]
            Hidden,
        }
        "#,
    );

    assert_contains(
        &output,
        quote! {
            ::multitude::de::__local_private::LocalTaggedContent::into_internally_tagged_unit::<__D::Error>(
                __payload,
                true,
            )?
        },
    );
    assert_contains(
        &output,
        quote! {
            ::multitude::de::__local_private::LocalTaggedContent::deserialize_struct(
                deserializer,
                "WireInput",
                &["kind"],
            )?
        },
    );
    assert_contains(
        &output,
        quote! {
            __Serde::Deserializer::deserialize_struct(
                __payload.into_deserializer::<__D::Error>(),
                stringify!(RecordVariant),
                &["named-value", "old_value"],
                __MultitudeVisitorForInputVariant1 {
                    arena,
                    marker: ::core::marker::PhantomData
                },
            )
        },
    );
    assert_contains(
        &output,
        quote! { "legacy_unit" => ::core::result::Result::Ok(__MultitudeVariantForInput::Variant0) },
    );
    assert_contains(
        &output,
        quote! { "record" => ::core::result::Result::Ok(__MultitudeVariantForInput::Variant1) },
    );
    assert_contains(
        &output,
        quote! { "legacy_record" => ::core::result::Result::Ok(__MultitudeVariantForInput::Variant1) },
    );
    assert_contains(
        &output,
        quote! {
            __Serde::de::DeserializeSeed::deserialize(
                __MultitudeVisitorForInputVariant2Seed {
                    arena,
                    marker: ::core::marker::PhantomData
                },
                __payload.into_deserializer::<__D::Error>(),
            )?
        },
    );
    assert_contains(&output, quote! { decode_custom_unit(deserializer) });
}

#[test]
fn local_internal_enum_generates_skipped_singleton_unit_decoder() {
    let output = local_expansion(
        r#"
        #[serde(tag = "kind", deny_unknown_fields)]
        enum Input {
            Skipped(#[serde(skip)] u32),
            CustomSkipped(#[serde(skip, default = "make_default")] u32),
        }
        "#,
    );

    assert_occurrences(
        &output,
        quote! {
            ::multitude::de::__local_private::LocalTaggedContent::into_internally_tagged_unit::<__D::Error>(
                __payload,
                true,
            )?
        },
        2,
    );
    assert_contains(&output, quote! { Input::Skipped(::core::default::Default::default()) });
    assert_contains(&output, quote! { Input::CustomSkipped(make_default()) });
}

fn local_adjacent_enum_expansion() -> TokenStream {
    local_expansion(
        r#"
        #[serde(rename_all = "SCREAMING_SNAKE_CASE", tag = "kind", content = "data")]
        enum Input {
            Unit,
            CustomField(#[multitude(deserialize_with = "decode_field")] u8),
            Defaulted(#[serde(default = "make_default")] u16),
            Pair(u32, #[serde(skip)] u64),
            #[serde(deserialize_with = "decode_variant")]
            CustomVariant(u8, u16),
            #[serde(rename_all = "camelCase")]
            Named {
                #[multitude(deserialize_with = "decode_named_field")]
                custom_value: u32,
                #[serde(
                    rename = "wireValue",
                    alias = "legacy_value",
                    default = "make_default"
                )]
                named_value: u64,
            },
            PairWithSkippedFirst(#[serde(skip)] u8, u16),
            SkippedSingleton(#[serde(skip)] u32),
            #[serde(skip)]
            Hidden,
        }
        "#,
    )
}

#[test]
fn local_adjacent_enum_generates_unit_newtype_and_tuple_visitors() {
    let output = local_adjacent_enum_expansion();
    assert_occurrences(
        &output,
        quote! {
            let __payload = __payload
                .unwrap_or(::multitude::de::__local_private::LocalTaggedContent::Unit)
                .into_deserializer::<__D::Error>();
        },
        2,
    );
    assert_contains(&output, quote! { struct __MultitudeVisitorForInputVariant0<'de, __A> });
    assert_contains(
        &output,
        quote! {
            __Serde::Deserializer::deserialize_unit_struct(
                __payload,
                stringify!(Unit),
                __MultitudeVisitorForInputVariant0 {
                    arena,
                    marker: ::core::marker::PhantomData
                },
            )
        },
    );
    assert_contains(
        &output,
        quote! {
            ::multitude::de::__local_private::LocalTaggedContent::missing_field_deserializer::<__D::Error>("data")
        },
    );
    assert_contains(&output, quote! { decode_field(self.arena, deserializer) });
    assert_contains(&output, quote! { decode_variant(deserializer) });
    assert_contains(
        &output,
        quote! {
            struct __MultitudeVisitorForInputVariant1Field0Seed<'de, __A>
        },
    );
    assert_contains(
        &output,
        quote! {
            __Serde::de::DeserializeSeed::deserialize(
                __MultitudeVisitorForInputVariant1Field0Seed {
                    arena: arena,
                    marker: ::core::marker::PhantomData
                },
                __payload,
            )?
        },
    );
    assert_contains(&output, quote! { struct __MultitudeVisitorForInputVariant4Seed<'de, __A> });
    assert_contains(
        &output,
        quote! {
            __MultitudeVisitorForInputVariant4Seed {
                arena,
                marker: ::core::marker::PhantomData
            }
        },
    );
    assert_contains(&output, quote! { Input::CustomVariant(__value.0, __value.1) });
    assert_contains(
        &output,
        quote! {
            __Serde::Deserializer::deserialize_tuple_struct(
                __payload,
                stringify!(Pair),
                1usize,
                __MultitudeVisitorForInputVariant3 {
                    arena,
                    marker: ::core::marker::PhantomData
                },
            )
        },
    );
    assert_contains(&output, quote! { struct __MultitudeVisitorForInputVariant3<'de, __A> });
    assert_contains(
        &output,
        quote! { "UNIT" => ::core::result::Result::Ok(__MultitudeVariantForInput::Variant0) },
    );
}

#[test]
fn local_adjacent_enum_preserves_named_and_skipped_fields() {
    let output = local_adjacent_enum_expansion();
    assert_contains(
        &output,
        quote! { "wireValue" => ::core::result::Result::Ok(__MultitudeFieldForInputVariant5::Field1) },
    );
    assert_contains(
        &output,
        quote! { "legacy_value" => ::core::result::Result::Ok(__MultitudeFieldForInputVariant5::Field1) },
    );
    assert_contains(
        &output,
        quote! { __MultitudeVisitorForInputVariant5Field0Seed { arena: self.arena, marker: ::core::marker::PhantomData } },
    );
    assert_contains(&output, quote! { decode_named_field(self.arena, deserializer) });
    assert_contains(
        &output,
        quote! {
            __Serde::Deserializer::deserialize_tuple_struct(
                __payload,
                stringify!(PairWithSkippedFirst),
                1usize,
                __MultitudeVisitorForInputVariant6 {
                    arena,
                    marker: ::core::marker::PhantomData
                },
            )
        },
    );
    assert_contains(&output, quote! { struct __MultitudeVisitorForInputVariant6<'de, __A> });
    assert_contains(&output, quote! { struct __MultitudeVisitorForInputVariant7<'de, __A> });
    assert_contains(
        &output,
        quote! {
            __Serde::Deserializer::deserialize_struct(
                __payload,
                stringify!(Named),
                &["customValue", "wireValue", "legacy_value"],
                __MultitudeVisitorForInputVariant5 {
                    arena,
                    marker: ::core::marker::PhantomData
                },
            )
        },
    );
    assert_contains(&output, quote! { make_default() });
    assert!(!output.to_string().contains("visit_none"), "{output}");
}

#[test]
fn local_untagged_enum_accepts_absent_unit_payload_and_reports_custom_expectation() {
    let output = local_expansion(
        r#"
        #[serde(untagged, rename_all = "kebab-case", expecting = "a local input")]
        enum Input<'a, T> {
            #[serde(alias = "nothing")]
            UnitVariant,
            Data {
                #[serde(rename = "wire_value", default)]
                value: (&'a T, T),
            },
            #[serde(skip)]
            Hidden,
        }
        "#,
    );

    assert_contains(
        &output,
        quote! {
            fn visit_none<__E>(self) -> ::core::result::Result<Self::Value, __E>
            where
                __E: __Serde::de::Error,
            {
                ::core::result::Result::Ok(Input::UnitVariant)
            }
        },
    );
    assert_contains(
        &output,
        quote! {
            __Serde::Deserializer::deserialize_map(
                __payload.into_deserializer::<__D::Error>(),
                __MultitudeVisitorForInputVariant1 {
                    arena,
                    marker: ::core::marker::PhantomData
                },
            )
        },
    );
    assert_contains(
        &output,
        quote! {
            __Serde::Deserializer::deserialize_unit_struct(
                __payload.into_deserializer::<__D::Error>(),
                stringify!(UnitVariant),
                __MultitudeVisitorForInputVariant0 {
                    arena,
                    marker: ::core::marker::PhantomData
                },
            )
        },
    );
    assert_contains(
        &output,
        quote! {
            let __captured =
                ::multitude::de::__local_private::LocalTaggedContent::deserialize(deserializer)?;
        },
    );
    assert_contains(&output, quote! { let __payload = __captured.clone(); });
    assert_contains(&output, quote! { let __payload = __captured; });
    assert_occurrences(&output, quote! { let __payload = __captured.clone(); }, 1);
    assert_occurrences(&output, quote! { let __payload = __captured; }, 1);
    assert_contains(
        &output,
        quote! {
            ::core::result::Result::Err(
                <__D::Error as __Serde::de::Error>::custom(
                    "a local input"
                )
            )
        },
    );
}

#[test]
fn local_untagged_enum_reports_the_default_expectation_and_preserves_last_payload() {
    let output = local_expansion(
        r"
        #[serde(untagged)]
        enum Input {
            First(u8),
            Second(u16),
            #[serde(skip)]
            Hidden,
        }
        ",
    );

    assert_contains(
        &output,
        quote! {
            ::core::result::Result::Err(
                <__D::Error as __Serde::de::Error>::custom(
                    "data did not match any enum variant"
                )
            )
        },
    );
    assert_occurrences(&output, quote! { let __payload = __captured.clone(); }, 1);
    assert_occurrences(&output, quote! { let __payload = __captured; }, 1);
}

#[test]
fn public_entrypoints_report_invalid_local_and_buffered_inputs() {
    let cases = [
        (quote! { not a derive input }, "expected one of: `struct`, `enum`, `union`"),
        (
            quote! { #[serde(untagged)] struct Input; },
            "Serde `tag`, `content`, and `untagged` attributes are only supported on enums",
        ),
        (
            quote! { #[serde(tag = "kind", content = "data", untagged)] enum Input { Unit } },
            "serde `untagged` cannot be combined with `tag` or `content`",
        ),
        (
            quote! {
                #[serde(tag = "kind")]
                enum Input {
                    #[serde(alias = "Second")]
                    First,
                    Second,
                }
            },
            "duplicate deserialization variant name or alias `Second`",
        ),
        (
            quote! {
                #[serde(tag = "kind")]
                enum Input {
                    Named {
                        #[serde(alias = "second")]
                        first: u8,
                        second: u16,
                    }
                }
            },
            "duplicate deserialization field name or alias `second`",
        ),
        (
            quote! {
                #[serde(tag = "kind")]
                enum Input {
                    #[serde(deserialize_with = "decode")]
                    Custom(#[serde(default, default)] u8),
                }
            },
            "duplicate default",
        ),
    ];

    for (source, message) in cases {
        let output = derive_local_deserialize_in(source, &parse_quote!(::multitude::de));
        assert!(
            output.to_string().contains("compile_error"),
            "expected diagnostic containing `compile_error`, got {output}"
        );
        assert!(output.to_string().contains(message), "expected `{message}` in {output}");
    }

    let output = derive_deserialize_in(
        quote! { #[serde(tag = "kind")] enum Input { Unit } },
        &parse_quote!(::multitude::de),
    );
    assert!(
        output
            .to_string()
            .contains("tagged and untagged serde enums cannot replay buffered Value payloads"),
        "{output}"
    );
}
