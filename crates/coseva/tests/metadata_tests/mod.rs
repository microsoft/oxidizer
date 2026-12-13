// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use coseva::{ByteRecord, FieldProjection, Location, Predicate, TextRecord};
use serde::de::{Error as _, Visitor};
use serde::ser::Impossible;
use serde::{Deserialize, Serialize, Serializer};

type MetadataError = serde::de::value::Error;

/// Protocol probe whose selected `Serializer` and `Deserializer` methods
/// deliberately fail with the received Serde metadata, without encoding or
/// decoding a payload.
struct Metadata;

macro_rules! unsupported_scalar {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method(self, _value: $ty) -> Result<(), MetadataError> {
                Err(MetadataError::custom("unexpected scalar"))
            }
        )*
    };
}

impl Serializer for Metadata {
    type Ok = ();
    type Error = MetadataError;
    type SerializeSeq = Impossible<(), MetadataError>;
    type SerializeTuple = Impossible<(), MetadataError>;
    type SerializeTupleStruct = Impossible<(), MetadataError>;
    type SerializeTupleVariant = Impossible<(), MetadataError>;
    type SerializeMap = Impossible<(), MetadataError>;
    type SerializeStruct = Impossible<(), MetadataError>;
    type SerializeStructVariant = Impossible<(), MetadataError>;

    unsupported_scalar! {
        serialize_bool(bool), serialize_i8(i8), serialize_i16(i16),
        serialize_i32(i32), serialize_i64(i64), serialize_u8(u8),
        serialize_u16(u16), serialize_u32(u32), serialize_u64(u64),
        serialize_f32(f32), serialize_f64(f64), serialize_char(char),
        serialize_str(&str), serialize_bytes(&[u8]),
    }

    fn serialize_none(self) -> Result<(), MetadataError> {
        Err(MetadataError::custom("unexpected none"))
    }
    fn serialize_some<T: Serialize + ?Sized>(self, _value: &T) -> Result<(), MetadataError> {
        Err(MetadataError::custom("unexpected some"))
    }
    fn serialize_unit(self) -> Result<(), MetadataError> {
        Err(MetadataError::custom("unexpected unit"))
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<(), MetadataError> {
        self.serialize_unit()
    }
    fn serialize_unit_variant(self, _name: &'static str, _variant_index: u32, _variant: &'static str) -> Result<(), MetadataError> {
        self.serialize_unit()
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _name: &'static str, _value: &T) -> Result<(), MetadataError> {
        self.serialize_unit()
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _value: &T,
    ) -> Result<(), MetadataError> {
        self.serialize_unit()
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, MetadataError> {
        Err(MetadataError::custom(format!("sequence {len:?}")))
    }
    fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, MetadataError> {
        Err(MetadataError::custom("unexpected tuple"))
    }
    fn serialize_tuple_struct(self, _name: &'static str, _len: usize) -> Result<Self::SerializeTupleStruct, MetadataError> {
        Err(MetadataError::custom("unexpected tuple struct"))
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleVariant, MetadataError> {
        Err(MetadataError::custom("unexpected tuple variant"))
    }
    fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, MetadataError> {
        Err(MetadataError::custom("unexpected map"))
    }
    fn serialize_struct(self, name: &'static str, len: usize) -> Result<Self::SerializeStruct, MetadataError> {
        Err(MetadataError::custom(format!("struct {name} {len}")))
    }
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, MetadataError> {
        Err(MetadataError::custom("unexpected struct variant"))
    }
}

impl<'de> serde::Deserializer<'de> for Metadata {
    type Error = MetadataError;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, MetadataError> {
        Err(MetadataError::custom("unexpected self-describing request"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, MetadataError> {
        Err(MetadataError::custom(format!("struct {name} {fields:?}")))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
    }
}

#[test]
fn record_serialization_supplies_exact_lengths_for_non_self_describing_formats() {
    let bytes: ByteRecord = ["a", "b"].into_iter().collect();
    assert_eq!(bytes.serialize(Metadata).expect_err("metadata").to_string(), "sequence Some(2)");
    let text: TextRecord = ["a", "b"].into_iter().collect();
    assert_eq!(text.serialize(Metadata).expect_err("metadata").to_string(), "sequence Some(2)");
    let mut reader = super::unheaded(b"a,b\n");
    let mut line = reader.next_line().expect("parse").expect("row");
    let record = line.record().expect("record");
    assert_eq!(record.serialize(Metadata).expect_err("metadata").to_string(), "sequence Some(2)");
}

#[test]
fn location_serialization_preserves_schema_name_and_field_count() {
    assert_eq!(
        Location::UNKNOWN.serialize(Metadata).expect_err("metadata").to_string(),
        "struct Location 4"
    );
}

#[test]
fn predicate_serialization_preserves_schema_name_and_field_count() {
    assert_eq!(
        Predicate::equals(2, "value").serialize(Metadata).expect_err("metadata").to_string(),
        "struct PredicateData 3"
    );
}

#[test]
fn location_deserialization_requests_expected_schema_fields() {
    assert_eq!(
        Location::deserialize(Metadata).expect_err("metadata").to_string(),
        "struct Location [\"byte\", \"line\", \"record\", \"field\"]"
    );
}

#[test]
fn malformed_byte_record_data_returns_descriptive_error() {
    let error = serde_json::from_str::<ByteRecord>("true").expect_err("not a sequence");
    assert!(error.to_string().contains("a sequence of byte fields or nulls"));
}

#[test]
fn malformed_field_projection_data_returns_error() {
    serde_json::from_str::<FieldProjection>("[1,\"bad\"]").expect_err("projection indices must be integers");
}

#[test]
fn missing_predicate_fields_return_error() {
    serde_json::from_str::<Predicate>("{}").expect_err("predicate fields are required");
}
