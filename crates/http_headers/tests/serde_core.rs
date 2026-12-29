// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde coverage for core types that need no header families.

use http_headers::sink::EncodedValues;
use http_headers::{FieldName, FieldSensitivity, FieldValue};
use serde::de::value::{BorrowedBytesDeserializer, Error as ValueError};
use serde::de::{DeserializeSeed, EnumAccess, IntoDeserializer, VariantAccess, Visitor};
use serde::{Deserialize, Deserializer, forward_to_deserialize_any};

#[test]
fn core_types_round_trip_through_serde_without_http() {
    let name = FieldName::from_static("x-serde-standalone");
    let decoded_name: FieldName = serde_json::from_str(&serde_json::to_string(&name).expect("serialize name")).expect("deserialize name");
    assert_eq!(decoded_name, name);

    let mut value = FieldValue::from_static("secret-token");
    value.set_sensitivity(FieldSensitivity::Sensitive);
    let decoded_value: FieldValue =
        serde_json::from_str(&serde_json::to_string(&value).expect("serialize value")).expect("deserialize value");
    assert_eq!(decoded_value, value);
    assert!(decoded_value.is_sensitive());
}

#[test]
fn serde_malformed_keys_sequences_and_field_name_are_errors_not_panics() {
    for json in [
        r#"{"bytes":[],"sensitivity":"NonSensitive", 1:0}"#,
        r#"{"bytes":[],"sensitivity":"NonSensitive","#,
        r"[[97], tru]",
    ] {
        assert!(serde_json::from_str::<FieldValue>(json).err().is_some(), "{json}");
    }
    assert!(serde_json::from_str::<FieldName>("true").err().is_some());
}

#[test]
fn core_types_preserve_names_bytes_sensitivity_and_line_boundaries() {
    let name = FieldName::try_from_bytes("X-Example").unwrap();
    let decoded_name: FieldName = serde_json::from_str(&serde_json::to_string(&name).unwrap()).unwrap();
    assert_eq!(decoded_name.as_str(), "x-example");

    let binary = FieldValue::from_bytes(b"text\x80")
        .unwrap()
        .with_sensitivity(FieldSensitivity::Sensitive);
    let decoded_binary: FieldValue = serde_json::from_str(&serde_json::to_string(&binary).unwrap()).unwrap();
    assert_eq!(decoded_binary.as_bytes(), b"text\x80");
    assert!(decoded_binary.is_sensitive());

    let values = EncodedValues::from_vec(vec![
        FieldValue::from_static("first"),
        FieldValue::from_static("second").with_sensitivity(FieldSensitivity::Sensitive),
    ]);
    let decoded_values: EncodedValues = serde_json::from_str(&serde_json::to_string(&values).unwrap()).unwrap();
    let decoded_values = decoded_values.into_iter().collect::<Vec<_>>();
    assert_eq!(decoded_values.len(), 2);
    assert_eq!(decoded_values[0].as_bytes(), b"first");
    assert_eq!(decoded_values[1].as_bytes(), b"second");
    assert!(decoded_values[1].is_sensitive());
}

#[test]
fn core_types_pin_the_successful_serde_representation() {
    const NAME: &str = r#""x-example""#;
    const SENSITIVE_BINARY: &str = r#"{"bytes":[116,101,120,116,128],"sensitivity":"Sensitive"}"#;
    const ENCODED_VALUES: &str =
        r#"[{"bytes":[102,105,114,115,116],"sensitivity":"NonSensitive"},{"bytes":[115,101,99,111,110,100],"sensitivity":"Sensitive"}]"#;

    let name: FieldName = serde_json::from_str(NAME).unwrap();
    assert_eq!(name.as_str(), "x-example");
    assert_eq!(serde_json::to_string(&name).unwrap(), NAME);

    let binary: FieldValue = serde_json::from_str(SENSITIVE_BINARY).unwrap();
    assert_eq!(binary.as_bytes(), b"text\x80");
    assert!(binary.is_sensitive());
    assert_eq!(serde_json::to_string(&binary).unwrap(), SENSITIVE_BINARY);

    let values: EncodedValues = serde_json::from_str(ENCODED_VALUES).unwrap();
    let lines = values.iter().collect::<Vec<_>>();
    assert_eq!(lines[0].as_bytes(), b"first");
    assert_eq!(lines[1].as_bytes(), b"second");
    assert!(!lines[0].is_sensitive());
    assert!(lines[1].is_sensitive());
    assert_eq!(serde_json::to_string(&values).unwrap(), ENCODED_VALUES);
}

#[test]
fn sensitivity_deserializer_handles_u64_str_and_bytes_variants_and_empty_encoded_values() {
    struct UnitVariantAccess;

    impl<'de> VariantAccess<'de> for UnitVariantAccess {
        type Error = ValueError;

        fn unit_variant(self) -> Result<(), Self::Error> {
            Ok(())
        }

        fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, _seed: T) -> Result<T::Value, Self::Error> {
            Err(serde::de::Error::custom("unexpected newtype variant"))
        }

        fn tuple_variant<V: Visitor<'de>>(self, _len: usize, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("unexpected tuple variant"))
        }

        fn struct_variant<V: Visitor<'de>>(self, _fields: &'static [&'static str], _visitor: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("unexpected struct variant"))
        }
    }

    enum VariantKey {
        U64(u64),
        Bytes(&'static [u8]),
    }

    struct EnumDeserializer(VariantKey);

    impl<'de> EnumAccess<'de> for EnumDeserializer {
        type Error = ValueError;
        type Variant = UnitVariantAccess;

        fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error> {
            let value = match self.0 {
                VariantKey::U64(index) => seed.deserialize(index.into_deserializer())?,
                VariantKey::Bytes(bytes) => seed.deserialize(BorrowedBytesDeserializer::new(bytes))?,
            };
            Ok((value, UnitVariantAccess))
        }
    }

    impl<'de> Deserializer<'de> for EnumDeserializer {
        type Error = ValueError;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.visit_enum(self)
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
            option unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
            ignored_any
        }
    }

    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::U64(0))).unwrap(),
        FieldSensitivity::NonSensitive
    );
    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::U64(1))).unwrap(),
        FieldSensitivity::Sensitive
    );
    let _ = FieldSensitivity::deserialize(EnumDeserializer(VariantKey::U64(2))).unwrap_err();

    let _ = serde_json::from_str::<FieldSensitivity>(r#""Unknown""#).unwrap_err();

    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::Bytes(b"NonSensitive"))).unwrap(),
        FieldSensitivity::NonSensitive
    );
    assert_eq!(
        FieldSensitivity::deserialize(EnumDeserializer(VariantKey::Bytes(b"Sensitive"))).unwrap(),
        FieldSensitivity::Sensitive
    );
    let _ = FieldSensitivity::deserialize(EnumDeserializer(VariantKey::Bytes(b"Unknown"))).unwrap_err();

    let empty: EncodedValues = serde_json::from_str("[]").unwrap();
    assert!(empty.is_empty());
}
