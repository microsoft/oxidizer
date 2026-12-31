// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::convert::Infallible;
use std::fmt;
#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
use std::iter;

use serde::de::{DeserializeSeed, EnumAccess, Error as SerdeError, IgnoredAny, MapAccess, SeqAccess, Unexpected, VariantAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
use crate::DecodeMode;
#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
use crate::Field;
#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
use crate::SingleValueField;
use crate::field_value::INLINE_CAPACITY;
#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-set-cookie"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
use crate::headers::*;
use crate::sink::{EncodedValues, FieldSensitivity};
#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-set-cookie"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
use crate::source::{FieldLines, FieldSource, MAX_CUSTOM_FIELD_BYTES, MAX_CUSTOM_FIELD_LINES};
use crate::{DecodeErrorKind, FieldName, FieldValue, FieldValueRef};

const FIELD_VALUE_FIELDS: &[&str] = &["bytes", "sensitivity"];
// Bound speculative allocation from untrusted Serde size hints.
const SIZE_HINT_RESERVE_LIMIT: usize = 1_024;

const FIELD_SENSITIVITY_VARIANTS: &[&str] = &["NonSensitive", "Sensitive"];

impl Serialize for FieldSensitivity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::NonSensitive => serializer.serialize_unit_variant("FieldSensitivity", 0, "NonSensitive"),
            Self::Sensitive => serializer.serialize_unit_variant("FieldSensitivity", 1, "Sensitive"),
        }
    }
}

impl<'de> Deserialize<'de> for FieldSensitivity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct VariantIdentifier;

        impl Visitor<'_> for VariantIdentifier {
            type Value = FieldSensitivity;

            #[cfg_attr(coverage_nightly, coverage(off))]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("variant identifier")
            }

            fn visit_u64<E: SerdeError>(self, v: u64) -> Result<Self::Value, E> {
                match v {
                    0 => Ok(FieldSensitivity::NonSensitive),
                    1 => Ok(FieldSensitivity::Sensitive),
                    _ => Err(E::invalid_value(Unexpected::Unsigned(v), &"variant index 0 <= i < 2")),
                }
            }

            fn visit_str<E: SerdeError>(self, v: &str) -> Result<Self::Value, E> {
                match v {
                    "NonSensitive" => Ok(FieldSensitivity::NonSensitive),
                    "Sensitive" => Ok(FieldSensitivity::Sensitive),
                    _ => Err(E::unknown_variant(v, FIELD_SENSITIVITY_VARIANTS)),
                }
            }

            fn visit_bytes<E: SerdeError>(self, v: &[u8]) -> Result<Self::Value, E> {
                match v {
                    b"NonSensitive" => Ok(FieldSensitivity::NonSensitive),
                    b"Sensitive" => Ok(FieldSensitivity::Sensitive),
                    _ => {
                        let value = String::from_utf8_lossy(v);
                        Err(E::unknown_variant(&value, FIELD_SENSITIVITY_VARIANTS))
                    }
                }
            }
        }

        struct FieldSensitivityVisitor;

        impl<'de> Visitor<'de> for FieldSensitivityVisitor {
            type Value = FieldSensitivity;

            #[cfg_attr(coverage_nightly, coverage(off))]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("enum FieldSensitivity")
            }

            fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
                struct Seed;
                impl<'de> DeserializeSeed<'de> for Seed {
                    type Value = FieldSensitivity;

                    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
                        deserializer.deserialize_identifier(VariantIdentifier)
                    }
                }
                let (variant, access) = data.variant_seed(Seed)?;
                access.unit_variant()?;
                Ok(variant)
            }
        }

        deserializer.deserialize_enum("FieldSensitivity", FIELD_SENSITIVITY_VARIANTS, FieldSensitivityVisitor)
    }
}

struct FieldValueRepr<'a> {
    bytes: &'a [u8],
    sensitivity: FieldSensitivity,
}

impl Serialize for FieldValueRepr<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("FieldValueRepr", 2)?;
        state.serialize_field("bytes", self.bytes)?;
        state.serialize_field("sensitivity", &self.sensitivity)?;
        state.end()
    }
}

#[derive(Clone, Copy)]
enum FieldValueField {
    Bytes,
    Sensitivity,
    Other,
}

impl<'de> Deserialize<'de> for FieldValueField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldVisitor;

        impl Visitor<'_> for FieldVisitor {
            type Value = FieldValueField;

            #[cfg_attr(coverage_nightly, coverage(off))]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("`bytes` or `sensitivity`")
            }

            fn visit_u64<E: SerdeError>(self, v: u64) -> Result<Self::Value, E> {
                match v {
                    0 => Ok(FieldValueField::Bytes),
                    1 => Ok(FieldValueField::Sensitivity),
                    _ => Err(E::invalid_value(Unexpected::Unsigned(v), &self)),
                }
            }

            fn visit_str<E: SerdeError>(self, v: &str) -> Result<Self::Value, E> {
                Ok(match v {
                    "bytes" => FieldValueField::Bytes,
                    "sensitivity" => FieldValueField::Sensitivity,
                    _ => FieldValueField::Other,
                })
            }

            fn visit_bytes<E: SerdeError>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(match v {
                    b"bytes" => FieldValueField::Bytes,
                    b"sensitivity" => FieldValueField::Sensitivity,
                    _ => FieldValueField::Other,
                })
            }
        }

        deserializer.deserialize_identifier(FieldVisitor)
    }
}

struct SourceLimitExceededSeed {
    message: &'static str,
}

impl<'de> DeserializeSeed<'de> for SourceLimitExceededSeed {
    type Value = Infallible;

    fn deserialize<D: Deserializer<'de>>(self, _deserializer: D) -> Result<Self::Value, D::Error> {
        Err(D::Error::custom(format_args!(
            "{}: {}",
            DecodeErrorKind::SourceLimitExceeded,
            self.message
        )))
    }
}

struct FieldBytesSeed {
    limit: Option<usize>,
}

type FieldByteBuf = smallvec::SmallVec<[u8; INLINE_CAPACITY]>;

impl<'de> DeserializeSeed<'de> for FieldBytesSeed {
    type Value = FieldByteBuf;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct BytesVisitor {
            limit: Option<usize>,
        }

        impl<'de> Visitor<'de> for BytesVisitor {
            type Value = FieldByteBuf;

            #[cfg_attr(coverage_nightly, coverage(off))]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.limit {
                    Some(limit) => write!(formatter, "at most {limit} field-value bytes"),
                    None => formatter.write_str("field-value bytes"),
                }
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                // #[gamma::skip(literal.int_increment, fallback.unwrap_or_to_default, expr.decrement, expr.increment, tag = "equivalent", reason = "Minor capacity variations stay bounded by SIZE_HINT_RESERVE_LIMIT while the independent loop enforces the exact byte limit")]
                let capacity = seq
                    .size_hint()
                    .unwrap_or(0)
                    .min(self.limit.unwrap_or(SIZE_HINT_RESERVE_LIMIT))
                    .min(SIZE_HINT_RESERVE_LIMIT);
                let mut bytes = FieldByteBuf::new();
                if capacity > bytes.capacity() {
                    bytes.reserve(capacity);
                }
                while self.limit.is_none_or(|limit| bytes.len() < limit) {
                    match seq.next_element()? {
                        Some(byte) => bytes.push(byte),
                        None => return Ok(bytes),
                    }
                }
                let _ = seq.next_element_seed(SourceLimitExceededSeed {
                    message: "field-value byte budget exceeded",
                })?;
                Ok(bytes)
            }
        }

        deserializer.deserialize_seq(BytesVisitor { limit: self.limit })
    }
}

struct FieldValueSeed {
    byte_limit: Option<usize>,
}

impl<'de> DeserializeSeed<'de> for FieldValueSeed {
    type Value = FieldValue;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct FieldValueVisitor {
            byte_limit: Option<usize>,
        }

        impl FieldValueVisitor {
            fn finish<E: SerdeError>(bytes: Option<FieldByteBuf>, sensitivity: Option<FieldSensitivity>) -> Result<FieldValue, E> {
                let bytes = bytes.ok_or_else(|| E::missing_field("bytes"))?;
                let sensitivity = sensitivity.ok_or_else(|| E::missing_field("sensitivity"))?;
                let value = if bytes.spilled() {
                    FieldValue::try_from(bytes.into_vec())
                } else {
                    FieldValue::from_bytes(&bytes)
                };
                value.map(|value| value.with_sensitivity(sensitivity)).map_err(E::custom)
            }
        }

        impl<'de> Visitor<'de> for FieldValueVisitor {
            type Value = FieldValue;

            #[cfg_attr(coverage_nightly, coverage(off))]
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a field value with bytes and sensitivity")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let bytes = seq
                    .next_element_seed(FieldBytesSeed { limit: self.byte_limit })?
                    .ok_or_else(|| A::Error::invalid_length(0, &self))?;
                let sensitivity = seq.next_element()?.ok_or_else(|| A::Error::invalid_length(1, &self))?;
                Self::finish(Some(bytes), Some(sensitivity))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut bytes = None;
                let mut sensitivity = None;
                while let Some(field) = map.next_key()? {
                    match field {
                        FieldValueField::Bytes => {
                            if bytes.is_some() {
                                return Err(A::Error::duplicate_field("bytes"));
                            }
                            bytes = Some(map.next_value_seed(FieldBytesSeed { limit: self.byte_limit })?);
                        }
                        FieldValueField::Sensitivity => {
                            if sensitivity.is_some() {
                                return Err(A::Error::duplicate_field("sensitivity"));
                            }
                            sensitivity = Some(map.next_value()?);
                        }
                        FieldValueField::Other => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Self::finish(bytes, sensitivity)
            }
        }

        deserializer.deserialize_struct(
            "FieldValueRepr",
            FIELD_VALUE_FIELDS,
            FieldValueVisitor {
                byte_limit: self.byte_limit,
            },
        )
    }
}

#[derive(Clone, Copy)]
struct ListCounter {
    delimiter: u8,
    skip_empty: bool,
    backslash_escapes: bool,
    count: usize,
}

impl ListCounter {
    const fn new(delimiter: u8, skip_empty: bool, backslash_escapes: bool) -> Self {
        Self {
            delimiter,
            skip_empty,
            backslash_escapes,
            count: 0,
        }
    }

    fn observe(&mut self, name: &'static FieldName, bytes: &[u8]) -> Result<(), crate::DecodeError> {
        crate::source::update_list_item_count(
            name,
            bytes,
            self.delimiter,
            self.skip_empty,
            self.backslash_escapes,
            &mut self.count,
        )
    }
}

enum ListBudgets {
    None,
    One(ListCounter),
    Two(ListCounter, ListCounter),
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod field_identifier_tests {
    use serde::de::value::{Error, U32Deserializer};
    use serde::de::{DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor};
    use serde::{Deserialize, Deserializer, forward_to_deserialize_any};

    use super::{FieldBytesSeed, FieldValueField, FieldValueSeed, FieldValuesVisitor, ListBudgets};
    use crate::field_value::INLINE_CAPACITY;
    use crate::{FieldName, FieldValue};

    #[test]
    fn serde_field_identifier_accepts_numeric_ordinals_and_rejects_unknown_ones() {
        assert!(matches!(
            FieldValueField::deserialize(U32Deserializer::<Error>::new(0)).unwrap(),
            FieldValueField::Bytes
        ));
        assert!(matches!(
            FieldValueField::deserialize(U32Deserializer::<Error>::new(1)).unwrap(),
            FieldValueField::Sensitivity
        ));
        let error = FieldValueField::deserialize(U32Deserializer::<Error>::new(7)).err().unwrap();
        assert_eq!(error.to_string(), "invalid value: integer `7`, expected `bytes` or `sensitivity`");
    }

    struct NumericKeyFieldValueDeserializer<'a> {
        bytes: &'a [u8],
        sensitive: bool,
    }

    struct NumericKeyMapAccess<'a> {
        bytes: &'a [u8],
        sensitive: bool,
        index: u32,
    }

    impl<'de> MapAccess<'de> for NumericKeyMapAccess<'_> {
        type Error = Error;

        fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
            if self.index >= 2 {
                return Ok(None);
            }
            let key = self.index;
            self.index += 1;
            seed.deserialize(U32Deserializer::<Error>::new(key)).map(Some)
        }

        fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
            match self.index {
                1 => seed.deserialize(NoSkipByteSeqDeserializer {
                    bytes: self.bytes,
                    hint: Some(self.bytes.len()),
                }),
                2 => {
                    let variant = if self.sensitive { "Sensitive" } else { "NonSensitive" };
                    seed.deserialize(serde::de::value::StrDeserializer::<Error>::new(variant))
                }
                _ => unreachable!("only two numeric fields are yielded"),
            }
        }
    }

    impl<'de> Deserializer<'de> for NumericKeyFieldValueDeserializer<'_> {
        type Error = Error;

        fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(Error::custom("arbitrary value skipping unsupported"))
        }

        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _name: &'static str,
            _fields: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, Self::Error> {
            visitor.visit_map(NumericKeyMapAccess {
                bytes: self.bytes,
                sensitive: self.sensitive,
                index: 0,
            })
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option
            unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
        }
    }

    #[test]
    fn serde_field_value_deserializes_from_numeric_map_keys() {
        let value = FieldValue::deserialize(NumericKeyFieldValueDeserializer {
            bytes: b"secret-token",
            sensitive: true,
        })
        .unwrap();
        assert_eq!(value.as_bytes(), b"secret-token");
        assert!(value.is_sensitive());
    }

    struct NoSkipByteDeserializer(u8);

    impl<'de> Deserializer<'de> for NoSkipByteDeserializer {
        type Error = Error;

        fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(Error::custom("arbitrary value skipping unsupported"))
        }

        fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.visit_u8(self.0)
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u16 u32 u64 f32 f64 char str string bytes byte_buf option
            unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier ignored_any
        }
    }

    struct NoSkipByteSeqDeserializer<'a> {
        bytes: &'a [u8],
        hint: Option<usize>,
    }

    struct NoSkipByteSeqAccess<'a> {
        bytes: &'a [u8],
        index: usize,
        hint: Option<usize>,
    }

    impl<'de> SeqAccess<'de> for NoSkipByteSeqAccess<'_> {
        type Error = Error;

        fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
            let Some(&byte) = self.bytes.get(self.index) else {
                return Ok(None);
            };
            self.index += 1;
            seed.deserialize(NoSkipByteDeserializer(byte)).map(Some)
        }

        fn size_hint(&self) -> Option<usize> {
            self.hint
        }
    }

    impl<'de> Deserializer<'de> for NoSkipByteSeqDeserializer<'_> {
        type Error = Error;

        fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(Error::custom("arbitrary value skipping unsupported"))
        }

        fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.visit_seq(NoSkipByteSeqAccess {
                bytes: self.bytes,
                index: 0,
                hint: self.hint,
            })
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option
            unit unit_struct newtype_struct tuple tuple_struct map struct enum identifier ignored_any
        }
    }

    struct NoSkipLinesDeserializer<'a> {
        lines: &'a [&'a [u8]],
    }

    struct NoSkipLinesSeqAccess<'a> {
        lines: &'a [&'a [u8]],
        index: usize,
    }

    impl<'de> SeqAccess<'de> for NoSkipLinesSeqAccess<'_> {
        type Error = Error;

        fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
            let Some(&line) = self.lines.get(self.index) else {
                return Ok(None);
            };
            self.index += 1;
            seed.deserialize(NumericKeyFieldValueDeserializer {
                bytes: line,
                sensitive: false,
            })
            .map(Some)
        }

        fn size_hint(&self) -> Option<usize> {
            Some(self.lines.len().saturating_sub(self.index))
        }
    }

    impl<'de> Deserializer<'de> for NoSkipLinesDeserializer<'_> {
        type Error = Error;

        fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(Error::custom("arbitrary value skipping unsupported"))
        }

        fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.visit_seq(NoSkipLinesSeqAccess {
                lines: self.lines,
                index: 0,
            })
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option
            unit unit_struct newtype_struct tuple tuple_struct map struct enum identifier ignored_any
        }
    }

    #[test]
    fn serde_budget_overruns_do_not_require_arbitrary_value_skipping() {
        let exact_bytes = FieldBytesSeed { limit: Some(2) }
            .deserialize(NoSkipByteSeqDeserializer {
                bytes: b"ab",
                hint: Some(2),
            })
            .unwrap();
        assert_eq!(exact_bytes.as_slice(), b"ab");

        let byte_err = FieldBytesSeed { limit: Some(2) }
            .deserialize(NoSkipByteSeqDeserializer {
                bytes: b"abc",
                hint: Some(3),
            })
            .unwrap_err();
        assert_eq!(byte_err.to_string(), "source limit exceeded: field-value byte budget exceeded");

        let exact_lines = NoSkipLinesDeserializer { lines: &[b"one"] }
            .deserialize_seq(FieldValuesVisitor {
                name: None,
                byte_limit: None,
                line_limit: Some(1),
            })
            .unwrap();
        assert_eq!(exact_lines.len(), 1);
        assert_eq!(exact_lines[0].as_bytes(), b"one");

        let line_err = NoSkipLinesDeserializer { lines: &[b"one", b"two"] }
            .deserialize_seq(FieldValuesVisitor {
                name: None,
                byte_limit: None,
                line_limit: Some(1),
            })
            .unwrap_err();
        assert_eq!(line_err.to_string(), "source limit exceeded: field-value line budget exceeded");
    }

    #[test]
    fn serde_staging_tracks_inline_and_spill_boundaries() {
        let inline_bytes = [b'a'; INLINE_CAPACITY];
        let spilled_bytes = [b'b'; INLINE_CAPACITY + 1];

        let inline_buf = FieldBytesSeed {
            limit: Some(INLINE_CAPACITY),
        }
        .deserialize(NoSkipByteSeqDeserializer {
            bytes: &inline_bytes,
            hint: Some(INLINE_CAPACITY),
        })
        .unwrap();
        assert!(!inline_buf.spilled());
        assert_eq!(inline_buf.as_slice(), &inline_bytes);

        let spilled_buf = FieldBytesSeed {
            limit: Some(INLINE_CAPACITY + 1),
        }
        .deserialize(NoSkipByteSeqDeserializer {
            bytes: &spilled_bytes,
            hint: Some(INLINE_CAPACITY + 1),
        })
        .unwrap();
        assert!(spilled_buf.spilled());
        assert_eq!(spilled_buf.as_slice(), &spilled_bytes);

        let inline_value = FieldValueSeed {
            byte_limit: Some(INLINE_CAPACITY),
        }
        .deserialize(NumericKeyFieldValueDeserializer {
            bytes: &inline_bytes,
            sensitive: false,
        })
        .unwrap();
        assert_eq!(inline_value.as_bytes(), &inline_bytes);

        let spilled_value = FieldValueSeed {
            byte_limit: Some(INLINE_CAPACITY + 1),
        }
        .deserialize(NumericKeyFieldValueDeserializer {
            bytes: &spilled_bytes,
            sensitive: false,
        })
        .unwrap();
        assert_eq!(spilled_value.as_bytes(), &spilled_bytes);

        let over_inline = FieldValueSeed {
            byte_limit: Some(INLINE_CAPACITY),
        }
        .deserialize(NumericKeyFieldValueDeserializer {
            bytes: &spilled_bytes,
            sensitive: false,
        })
        .unwrap_err();
        assert_eq!(over_inline.to_string(), "source limit exceeded: field-value byte budget exceeded");
    }

    struct StructName;

    impl<'de> Deserializer<'de> for StructName {
        type Error = Error;

        fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
            Err(Error::custom("expected a struct"))
        }

        fn deserialize_struct<V: Visitor<'de>>(
            self,
            name: &'static str,
            _fields: &'static [&'static str],
            _visitor: V,
        ) -> Result<V::Value, Self::Error> {
            Err(Error::custom(name))
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option
            unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
        }
    }

    #[test]
    fn serde_field_value_passes_its_struct_name_to_the_format() {
        assert_eq!(
            crate::FieldValue::deserialize(StructName).unwrap_err().to_string(),
            "FieldValueRepr"
        );
    }

    #[test]
    fn serde_budget_grammar_flags_and_counts_match_each_header() {
        for (name, delimiter, skip_empty, escapes, wire, expected) in [
            (&FieldName::CacheControl, b',', true, true, b"\"a\\\",b,c".as_slice(), 1),
            (&FieldName::ContentLength, b',', false, true, b",1,", 3),
            (&FieldName::ContentType, b';', false, true, b"a;\"b\\\";c;d", 2),
            (&FieldName::IfMatch, b',', true, false, b"\"a\\\",b,c", 3),
        ] {
            let mut budgets = ListBudgets::for_name(Some(name));
            budgets.observe(Some(name), wire).unwrap();
            let ListBudgets::One(counter) = budgets else {
                panic!("one budget is required for {name}");
            };
            assert_eq!(counter.delimiter, delimiter);
            assert_eq!(counter.skip_empty, skip_empty);
            assert_eq!(counter.backslash_escapes, escapes);
            assert_eq!(counter.count, expected, "{name}");
        }
    }
}

impl ListBudgets {
    fn for_name(name: Option<&'static FieldName>) -> Self {
        let comma = || ListCounter::new(b',', true, true);
        let semicolon = || ListCounter::new(b';', false, true);
        match name {
            Some(
                &FieldName::CacheControl
                | &FieldName::Accept
                | &FieldName::AcceptEncoding
                | &FieldName::AcceptLanguage
                | &FieldName::Allow
                | &FieldName::Vary
                | &FieldName::AcceptRanges
                | &FieldName::Range
                | &FieldName::AccessControlAllowHeaders
                | &FieldName::AccessControlAllowMethods
                | &FieldName::AccessControlExposeHeaders
                | &FieldName::AccessControlRequestHeaders
                | &FieldName::ReferrerPolicy
                | &FieldName::SecWebSocketProtocol
                | &FieldName::SecWebSocketVersion,
            ) => Self::One(comma()),
            Some(&FieldName::ContentLength) => Self::One(ListCounter::new(b',', false, true)),
            Some(&FieldName::ContentType | &FieldName::StrictTransportSecurity) => Self::One(semicolon()),
            Some(&FieldName::IfMatch | &FieldName::IfNoneMatch) => Self::One(ListCounter::new(b',', true, false)),
            Some(&FieldName::SecWebSocketExtensions) => Self::Two(comma(), semicolon()),
            _ => Self::None,
        }
    }

    fn observe(&mut self, name: Option<&'static FieldName>, bytes: &[u8]) -> Result<(), crate::DecodeError> {
        let Some(name) = name else {
            return Ok(());
        };
        match self {
            Self::None => Ok(()),
            Self::One(counter) => counter.observe(name, bytes),
            Self::Two(first, second) => {
                first.observe(name, bytes)?;
                second.observe(name, bytes)
            }
        }
    }
}

struct FieldValuesVisitor {
    name: Option<&'static FieldName>,
    byte_limit: Option<usize>,
    line_limit: Option<usize>,
}

type FieldValueBuf = smallvec::SmallVec<[FieldValue; 1]>;

impl<'de> Visitor<'de> for FieldValuesVisitor {
    type Value = FieldValueBuf;

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line_limit {
            Some(limit) => write!(formatter, "at most {limit} field values"),
            None => formatter.write_str("a sequence of field values"),
        }
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        // #[gamma::skip(literal.int_increment, fallback.unwrap_or_to_default, expr.decrement, expr.increment, tag = "equivalent", reason = "Minor capacity variations stay bounded by SIZE_HINT_RESERVE_LIMIT while the independent loop enforces exact line and byte limits")]
        let capacity = seq
            .size_hint()
            .unwrap_or(0)
            .min(self.line_limit.unwrap_or(SIZE_HINT_RESERVE_LIMIT))
            .min(SIZE_HINT_RESERVE_LIMIT);
        let mut values = FieldValueBuf::new();
        if capacity > values.capacity() {
            values.reserve(capacity);
        }
        let mut total_bytes = 0_usize;
        let mut list_budgets = ListBudgets::for_name(self.name);
        while self.line_limit.is_none_or(|limit| values.len() < limit) {
            let remaining_bytes = self.byte_limit.map(|limit| limit - total_bytes);
            let Some(value) = seq.next_element_seed(FieldValueSeed {
                byte_limit: remaining_bytes,
            })?
            else {
                return Ok(values);
            };
            list_budgets.observe(self.name, value.as_bytes()).map_err(A::Error::custom)?;
            total_bytes = checked_total_bytes::<A::Error>(total_bytes, value.as_bytes().len())?;
            values.push(value);
        }
        let _ = seq.next_element_seed(SourceLimitExceededSeed {
            message: "field-value line budget exceeded",
        })?;
        Ok(values)
    }
}

fn checked_total_bytes<E: SerdeError>(total: usize, additional: usize) -> Result<usize, E> {
    total.checked_add(additional).ok_or_else(|| {
        E::custom(format_args!(
            "{}: aggregate field-value size overflow",
            DecodeErrorKind::SourceLimitExceeded
        ))
    })
}

fn deserialize_field_values<'de, D: Deserializer<'de>>(deserializer: D) -> Result<FieldValueBuf, D::Error> {
    deserializer.deserialize_seq(FieldValuesVisitor {
        name: None,
        byte_limit: None,
        line_limit: None,
    })
}

#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-set-cookie"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
fn deserialize_field_values_for<'de, D: Deserializer<'de>>(
    name: Option<&'static FieldName>,
    deserializer: D,
) -> Result<FieldValueBuf, D::Error> {
    deserializer.deserialize_seq(FieldValuesVisitor {
        name,
        byte_limit: Some(MAX_CUSTOM_FIELD_BYTES),
        line_limit: Some(MAX_CUSTOM_FIELD_LINES),
    })
}

#[derive(Clone, Copy)]
struct SerializedFieldValue<'a> {
    value: FieldValueRef<'a>,
    sensitivity: FieldSensitivity,
}

impl SerializedFieldValue<'_> {
    fn preserving(value: FieldValueRef<'_>) -> SerializedFieldValue<'_> {
        let sensitivity = if value.is_sensitive() {
            FieldSensitivity::Sensitive
        } else {
            FieldSensitivity::NonSensitive
        };
        SerializedFieldValue { value, sensitivity }
    }
}

impl Serialize for SerializedFieldValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        FieldValueRepr {
            bytes: self.value.as_bytes(),
            sensitivity: self.sensitivity,
        }
        .serialize(serializer)
    }
}

fn serialize_field_values<'a, S, I>(values: I, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
    I: IntoIterator<Item = FieldValueRef<'a>>,
{
    serializer.collect_seq(values.into_iter().map(SerializedFieldValue::preserving))
}

impl Serialize for FieldName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for FieldName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldNameVisitor;

        impl Visitor<'_> for FieldNameVisitor {
            type Value = FieldName;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an HTTP field name")
            }

            fn visit_str<E: SerdeError>(self, v: &str) -> Result<Self::Value, E> {
                if let Ok(name) = FieldName::try_from_bytes(v) {
                    return Ok(name);
                }
                #[cfg(any(test, feature = "http"))]
                if let Ok(name) = http::HeaderName::from_lowercase(v.as_bytes()) {
                    return Ok(FieldName::from(name));
                }
                Err(E::custom(crate::InvalidFieldName::new()))
            }
        }

        deserializer.deserialize_str(FieldNameVisitor)
    }
}

impl Serialize for FieldValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SerializedFieldValue::preserving(self.as_field_value_ref()).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for FieldValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        FieldValueSeed { byte_limit: None }.deserialize(deserializer)
    }
}

impl Serialize for EncodedValues {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(self.iter().map(FieldValue::as_field_value_ref), serializer)
    }
}

impl<'de> Deserialize<'de> for EncodedValues {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut values = deserialize_field_values(deserializer)?;
        Ok(match values.len() {
            0 => Self::new(),
            1 => Self::single(values.pop().expect("length was checked to be 1")),
            _ => Self::from_vec(values.into_vec()),
        })
    }
}

#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-set-cookie"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
struct SerdeSource {
    values: FieldValueBuf,
}

#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-set-cookie"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
impl FieldSource for SerdeSource {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        FieldLines::from_slice(name, &self.values)
    }
}

#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
fn serialize_single_owned<H, S>(value: &H::Owned, serializer: S) -> Result<S::Ok, S::Error>
where
    H: SingleValueField,
    S: Serializer,
{
    serialize_field_values(iter::once(H::as_field_value(value).as_field_value_ref()), serializer)
}

#[cfg(any(
    any(test, feature = "headers-authorization"),
    any(test, feature = "headers-cache-control"),
    any(test, feature = "headers-conditional"),
    any(test, feature = "headers-content-length"),
    any(test, feature = "headers-content-type"),
    any(test, feature = "headers-cors"),
    any(test, feature = "headers-etag"),
    any(test, feature = "headers-location"),
    any(test, feature = "headers-negotiation"),
    any(test, feature = "headers-range"),
    any(test, feature = "headers-security"),
    any(test, feature = "headers-user-agent"),
    any(test, feature = "headers-websocket"),
))]
fn deserialize_owned<'de, H, D>(deserializer: D) -> Result<H::Owned, D::Error>
where
    H: Field,
    D: Deserializer<'de>,
{
    let source = SerdeSource {
        values: deserialize_field_values_for(Some(H::name()), deserializer)?,
    };
    H::owned_with(&source, DecodeMode::Relaxed)
        .map_err(D::Error::custom)?
        .ok_or_else(|| D::Error::custom("an owned header must contain at least one field value"))
}

macro_rules! serde_deserialize_owned {
    ($($(#[$meta:meta])* ($header:ty, $owned:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl<'de> Deserialize<'de> for $owned {
                fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                    deserialize_owned::<$header, D>(deserializer)
                }
            }
        )+
    };
}

macro_rules! serde_single_owned {
    ($($(#[$meta:meta])* ($header:ty, $owned:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl Serialize for $owned {
                fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                    serialize_single_owned::<$header, S>(self, serializer)
                }
            }
        )+
    };
}

macro_rules! serde_values_owned {
    ($($(#[$meta:meta])* ($owned:ty, $method:ident)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl Serialize for $owned {
                fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                    serialize_field_values(self.$method(), serializer)
                }
            }
        )+
    };
}

serde_single_owned!(
    #[cfg(any(test, feature = "headers-negotiation"))]
    (Host, HostOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (Server, ServerOwned),
    #[cfg(any(test, feature = "headers-range"))]
    (ContentRange, ContentRangeOwned),
    #[cfg(any(test, feature = "headers-range"))]
    (Range, RangeOwned),
    #[cfg(any(test, feature = "headers-etag"))]
    (ETag, ETagOwned),
    #[cfg(any(test, feature = "headers-location"))]
    (Location, LocationOwned),
    #[cfg(any(test, feature = "headers-user-agent"))]
    (UserAgent, UserAgentOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfModifiedSince, IfModifiedSinceOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfUnmodifiedSince, IfUnmodifiedSinceOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfRange, IfRangeOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (LastModified, LastModifiedOwned),
    #[cfg(any(test, feature = "headers-security"))]
    (StrictTransportSecurity, StrictTransportSecurityOwned),
    #[cfg(any(test, feature = "headers-security"))]
    (XContentTypeOptions, XContentTypeOptionsOwned),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketAccept, SecWebSocketAcceptOwned),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketKey, SecWebSocketKeyOwned),
    #[cfg(any(test, feature = "headers-authorization"))]
    (Authorization<Basic>, AuthorizationOwned<Basic>),
    #[cfg(any(test, feature = "headers-authorization"))]
    (Authorization<Bearer>, AuthorizationOwned<Bearer>),
);

serde_values_owned!(
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptOwned, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptEncodingOwned, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptLanguageOwned, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AllowOwned, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (VaryOwned, values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowHeadersOwned, field_values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowMethodsOwned, field_values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlExposeHeadersOwned, field_values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlRequestHeadersOwned, field_values),
    #[cfg(any(test, feature = "headers-security"))]
    (ContentSecurityPolicyOwned, field_values),
    #[cfg(any(test, feature = "headers-security"))]
    (ReferrerPolicyOwned, field_values),
);

#[cfg(any(test, feature = "headers-cache-control"))]
impl Serialize for CacheControlOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(self.field_values(), serializer)
    }
}

#[cfg(any(test, feature = "headers-range"))]
impl Serialize for AcceptRangesOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(self.field_values(), serializer)
    }
}

#[cfg(any(test, feature = "headers-content-type"))]
impl Serialize for ContentTypeOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(iter::once(self.field_value()), serializer)
    }
}

#[cfg(any(test, feature = "headers-conditional"))]
impl Serialize for IfMatchOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(self.field_values(), serializer)
    }
}

#[cfg(any(test, feature = "headers-conditional"))]
impl Serialize for IfNoneMatchOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(self.field_values(), serializer)
    }
}

#[cfg(any(test, feature = "headers-websocket"))]
impl Serialize for SecWebSocketExtensionsOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(self.field_values(), serializer)
    }
}

#[cfg(any(test, feature = "headers-websocket"))]
impl Serialize for SecWebSocketProtocolOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(self.field_values(), serializer)
    }
}

#[cfg(any(test, feature = "headers-websocket"))]
impl Serialize for SecWebSocketVersionOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = self.field_value();
        serialize_field_values(iter::once(value.as_field_value_ref()), serializer)
    }
}

serde_deserialize_owned!(
    #[cfg(any(test, feature = "headers-cache-control"))]
    (CacheControl, CacheControlOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (Accept, AcceptOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptEncoding, AcceptEncodingOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptLanguage, AcceptLanguageOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (Allow, AllowOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (Host, HostOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (Server, ServerOwned),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (Vary, VaryOwned),
    #[cfg(any(test, feature = "headers-range"))]
    (AcceptRanges, AcceptRangesOwned),
    #[cfg(any(test, feature = "headers-range"))]
    (ContentRange, ContentRangeOwned),
    #[cfg(any(test, feature = "headers-range"))]
    (Range, RangeOwned),
    #[cfg(any(test, feature = "headers-etag"))]
    (ETag, ETagOwned),
    #[cfg(any(test, feature = "headers-location"))]
    (Location, LocationOwned),
    #[cfg(any(test, feature = "headers-user-agent"))]
    (UserAgent, UserAgentOwned),
    #[cfg(any(test, feature = "headers-content-type"))]
    (ContentType, ContentTypeOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfMatch, IfMatchOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfNoneMatch, IfNoneMatchOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfModifiedSince, IfModifiedSinceOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfUnmodifiedSince, IfUnmodifiedSinceOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfRange, IfRangeOwned),
    #[cfg(any(test, feature = "headers-conditional"))]
    (LastModified, LastModifiedOwned),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowHeaders, AccessControlAllowHeadersOwned),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowMethods, AccessControlAllowMethodsOwned),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlExposeHeaders, AccessControlExposeHeadersOwned),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlRequestHeaders, AccessControlRequestHeadersOwned),
    #[cfg(any(test, feature = "headers-security"))]
    (ContentSecurityPolicy, ContentSecurityPolicyOwned),
    #[cfg(any(test, feature = "headers-security"))]
    (ReferrerPolicy, ReferrerPolicyOwned),
    #[cfg(any(test, feature = "headers-security"))]
    (StrictTransportSecurity, StrictTransportSecurityOwned),
    #[cfg(any(test, feature = "headers-security"))]
    (XContentTypeOptions, XContentTypeOptionsOwned),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketAccept, SecWebSocketAcceptOwned),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketExtensions, SecWebSocketExtensionsOwned),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketKey, SecWebSocketKeyOwned),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketProtocol, SecWebSocketProtocolOwned),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketVersion, SecWebSocketVersionOwned),
    #[cfg(any(test, feature = "headers-authorization"))]
    (Authorization<Basic>, AuthorizationOwned<Basic>),
    #[cfg(any(test, feature = "headers-authorization"))]
    (Authorization<Bearer>, AuthorizationOwned<Bearer>),
);

#[cfg(any(test, feature = "headers-cors"))]
impl Serialize for AccessControlAllowCredentialsOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(iter::once(FieldValueRef::new(b"true")), serializer)
    }
}

#[cfg(any(test, feature = "headers-cors"))]
impl Serialize for AccessControlMaxAgeOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut buffer = itoa::Buffer::new();
        let value = FieldValueRef::new(buffer.format(self.seconds()).as_bytes());
        serialize_field_values(iter::once(value), serializer)
    }
}

#[cfg(any(test, feature = "headers-cors"))]
impl Serialize for AccessControlAllowOriginOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(iter::once(self.field_value().as_field_value_ref()), serializer)
    }
}

#[cfg(any(test, feature = "headers-cors"))]
impl Serialize for AccessControlRequestMethodOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_field_values(iter::once(self.field_value()), serializer)
    }
}

#[cfg(any(test, feature = "headers-content-length"))]
impl Serialize for ContentLengthOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut buffer = itoa::Buffer::new();
        let value = FieldValueRef::new(buffer.format(self.get()).as_bytes());
        serialize_field_values(iter::once(value), serializer)
    }
}

serde_deserialize_owned!(
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowCredentials, AccessControlAllowCredentialsOwned),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlMaxAge, AccessControlMaxAgeOwned),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowOrigin, AccessControlAllowOriginOwned),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlRequestMethod, AccessControlRequestMethodOwned),
    #[cfg(any(test, feature = "headers-content-length"))]
    (ContentLength, ContentLengthOwned),
);

#[cfg(any(test, feature = "headers-set-cookie"))]
impl Serialize for SetCookieOwned {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter().map(|value| SerializedFieldValue {
            value: value.as_field_value_ref(),
            sensitivity: FieldSensitivity::Sensitive,
        }))
    }
}

#[cfg(any(test, feature = "headers-set-cookie"))]
impl<'de> Deserialize<'de> for SetCookieOwned {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let source = SerdeSource {
            values: deserialize_field_values_for(
                // #[gamma::skip(option.some_to_none, tag = "equivalent", reason = "Both SetCookie and absent names select ListBudgets::None; byte and line admission limits do not depend on this optional name")]
                Some(SetCookie::name()),
                deserializer,
            )?,
        };
        if source.values.is_empty() {
            return Ok(Self::new());
        }
        SetCookie::owned(&source)
            .map_err(D::Error::custom)?
            .ok_or_else(nonempty_set_cookie_missing::<D::Error>)
    }
}

#[cfg(any(test, feature = "headers-set-cookie"))]
#[cfg_attr(coverage_nightly, coverage(off))] // Nonempty SerdeSource always provides Set-Cookie lines.
fn nonempty_set_cookie_missing<E: SerdeError>() -> E {
    E::custom(
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "equivalent", reason = "SerdeSource::lines is present for the already checked nonempty vector and SetCookie::owned returns Some for every present source; this error is unreachable")]
        "nonempty Set-Cookie values must decode as present",
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde::de::value::Error;

    use super::checked_total_bytes;

    #[test]
    fn aggregate_byte_count_preserves_representable_totals() {
        for (total, additional, expected) in [
            (0, 0, 0),
            (12, 34, 46),
            (0, usize::MAX, usize::MAX),
            (usize::MAX - 1, 1, usize::MAX),
        ] {
            assert_eq!(checked_total_bytes::<Error>(total, additional).unwrap(), expected);
        }
        assert_eq!(checked_total_bytes::<Error>(usize::MAX, 0).unwrap(), usize::MAX);
    }

    #[test]
    fn aggregate_byte_count_overflow_reports_source_limit_exceeded() {
        for (total, additional) in [(usize::MAX, 1), (1, usize::MAX), (usize::MAX, usize::MAX)] {
            assert_eq!(
                checked_total_bytes::<Error>(total, additional).unwrap_err().to_string(),
                "source limit exceeded: aggregate field-value size overflow"
            );
        }
    }
}
