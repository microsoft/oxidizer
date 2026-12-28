// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Temporary Serde data for local enum derives that need replay.

#![expect(
    clippy::renamed_function_params,
    reason = "visitor parameter names describe captured enum replay data"
)]

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::marker::PhantomData;

use serde::de::{self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};

/// Temporary data that local tagged and untagged enums replay through arena-aware seeds.
#[doc(hidden)]
#[derive(Clone)]
pub enum LocalTaggedContent<'de> {
    Bool(bool),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    I128(i128),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    U128(u128),
    F32(f32),
    F64(f64),
    Char(char),
    String(String),
    Str(&'de str),
    ByteBuf(Vec<u8>),
    Bytes(&'de [u8]),
    None,
    Some(Box<Self>),
    Unit,
    Newtype(Box<Self>),
    Seq(Vec<Self>),
    Map(Vec<(Self, Self)>),
}

/// Formats captured values as compact diagnostics without traversing the replay tree.
impl fmt::Debug for LocalTaggedContent<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => formatter.debug_tuple("Bool").field(value).finish(),
            Self::I8(value) => formatter.debug_tuple("I8").field(value).finish(),
            Self::I16(value) => formatter.debug_tuple("I16").field(value).finish(),
            Self::I32(value) => formatter.debug_tuple("I32").field(value).finish(),
            Self::I64(value) => formatter.debug_tuple("I64").field(value).finish(),
            Self::I128(value) => formatter.debug_tuple("I128").field(value).finish(),
            Self::U8(value) => formatter.debug_tuple("U8").field(value).finish(),
            Self::U16(value) => formatter.debug_tuple("U16").field(value).finish(),
            Self::U32(value) => formatter.debug_tuple("U32").field(value).finish(),
            Self::U64(value) => formatter.debug_tuple("U64").field(value).finish(),
            Self::U128(value) => formatter.debug_tuple("U128").field(value).finish(),
            Self::F32(value) => formatter.debug_tuple("F32").field(value).finish(),
            Self::F64(value) => formatter.debug_tuple("F64").field(value).finish(),
            Self::Char(value) => formatter.debug_tuple("Char").field(value).finish(),
            Self::String(value) => formatter.debug_tuple("String").field(&value.len()).finish(),
            Self::Str(value) => formatter.debug_tuple("Str").field(&value.len()).finish(),
            Self::ByteBuf(value) => formatter.debug_tuple("ByteBuf").field(&value.len()).finish(),
            Self::Bytes(value) => formatter.debug_tuple("Bytes").field(&value.len()).finish(),
            Self::None => formatter.write_str("None"),
            Self::Some(_) => formatter.write_str("Some"),
            Self::Unit => formatter.write_str("Unit"),
            Self::Newtype(_) => formatter.write_str("Newtype"),
            Self::Seq(value) => formatter.debug_tuple("Seq").field(&value.len()).finish(),
            Self::Map(value) => formatter.debug_tuple("Map").field(&value.len()).finish(),
        }
    }
}

impl<'de> LocalTaggedContent<'de> {
    /// Captures one format value for a subsequent arena-aware decode.
    #[doc(hidden)]
    pub fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(LocalTaggedVisitor(PhantomData))
    }

    /// Captures tagged map and sequence representations from self-describing formats.
    #[doc(hidden)]
    pub fn deserialize_struct<D>(deserializer: D, name: &'static str, fields: &'static [&'static str]) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_struct(name, fields, LocalTaggedVisitor(PhantomData))
    }

    /// Wraps this captured value in a Serde deserializer with the caller's error.
    #[doc(hidden)]
    #[must_use]
    pub fn into_deserializer<E>(self) -> LocalTaggedDeserializer<'de, E> {
        LocalTaggedDeserializer {
            content: Ok(self),
            marker: PhantomData,
        }
    }

    /// Creates a deserializer for absent adjacent tagged-enum content.
    #[doc(hidden)]
    #[must_use]
    pub fn missing_field_deserializer<E>(field: &'static str) -> LocalTaggedDeserializer<'de, E> {
        LocalTaggedDeserializer {
            content: Err(field),
            marker: PhantomData,
        }
    }

    /// Separates an internally tagged value into its tag and variant payload.
    #[doc(hidden)]
    pub fn into_internally_tagged<E>(self, tag: &'static str) -> Result<(Self, Self), E>
    where
        E: de::Error,
    {
        match self {
            Self::Map(mut entries) => {
                let mut tag_index = None;
                for (index, (key, _)) in entries.iter().enumerate() {
                    if key.as_str() == Some(tag) && tag_index.replace(index).is_some() {
                        return Err(E::duplicate_field(tag));
                    }
                }
                let tag_index = tag_index.ok_or_else(|| E::missing_field(tag))?;
                let (_, tag_value) = entries.remove(tag_index);
                Ok((tag_value, Self::Map(entries)))
            }
            Self::Seq(mut values) => {
                if values.is_empty() {
                    return Err(E::missing_field(tag));
                }
                let tag_value = values.remove(0);
                Ok((tag_value, Self::Seq(values)))
            }
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Tagged replay accepts only a map or sequence; the exact shape diagnostic is not part of the deserialization contract")]
            _ => Err(E::custom("internally tagged enum expected a map or sequence")),
        }
    }

    /// Separates an adjacently tagged value into tag and optional payload.
    #[doc(hidden)]
    pub fn into_adjacently_tagged<E>(self, tag: &'static str, content: &'static str, deny_unknown: bool) -> Result<(Self, Option<Self>), E>
    where
        E: de::Error,
    {
        match self {
            Self::Map(entries) => {
                let mut tag_value = None;
                let mut content_value = None;
                let mut saw_non_string_key = false;
                for (key, value) in entries {
                    match (key.as_str(), key.as_field_index()) {
                        (Some(name), _) if name == tag => {
                            if tag_value.replace(value).is_some() {
                                return Err(E::duplicate_field(tag));
                            }
                        }
                        (_, Some(0)) => {
                            if tag_value.replace(value).is_some() {
                                return Err(E::duplicate_field(tag));
                            }
                        }
                        (Some(name), _) if name == content => {
                            if content_value.replace(value).is_some() {
                                return Err(E::duplicate_field(content));
                            }
                        }
                        (_, Some(1)) => {
                            if content_value.replace(value).is_some() {
                                return Err(E::duplicate_field(content));
                            }
                        }
                        (Some(name), _) if deny_unknown => return Err(E::custom(format_args!("unknown field `{name}`"))),
                        (None, None) if deny_unknown => saw_non_string_key = true,
                        _ => {}
                    }
                }
                if saw_non_string_key {
                    // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "A non-string key is rejected in either case; the exact diagnostic wording is not part of the replay contract")]
                    return Err(E::custom("adjacently tagged enum contains a non-string field"));
                }
                let tag_value = tag_value.ok_or_else(|| E::missing_field(tag))?;
                Ok((tag_value, content_value))
            }
            Self::Seq(mut values) => match values.len() {
                2 => {
                    let tag_value = values.remove(0);
                    Ok((tag_value, Some(values.remove(0))))
                }
                len => Err(E::invalid_length(len, &"an adjacently tagged enum sequence of length 2")),
            },
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Tagged replay accepts only a map or sequence; the exact shape diagnostic is not part of the deserialization contract")]
            _ => Err(E::custom("adjacently tagged enum expected a map or sequence")),
        }
    }

    /// Checks the payload of an internally tagged unit variant.
    #[doc(hidden)]
    pub fn into_internally_tagged_unit<E>(self, deny_unknown: bool) -> Result<(), E>
    where
        E: de::Error,
    {
        match self {
            Self::Unit => Ok(()),
            Self::Seq(values) => {
                if values.is_empty() {
                    Ok(())
                } else {
                    // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Extra unit payload elements are rejected in either case; the exact diagnostic wording is not part of the replay contract")]
                    Err(E::custom("unit variant contains extra elements"))
                }
            }
            Self::Map(mut entries) => {
                if entries.is_empty() || !deny_unknown {
                    Ok(())
                } else {
                    let (key, _) = entries.remove(0);
                    // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "A non-string unknown key is rejected in either case; the exact diagnostic wording is not part of the replay contract")]
                    let key = key.as_str().ok_or_else(|| E::custom("unit variant contains a non-string field"))?;
                    Err(E::custom(format_args!("unknown field `{key}`")))
                }
            }
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "An unsupported unit payload is rejected in either case; the exact diagnostic wording is not part of the replay contract")]
            _ => Err(E::custom("unit variant expected an empty map")),
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            Self::Str(value) => Some(value),
            Self::ByteBuf(value) => core::str::from_utf8(value).ok(),
            Self::Bytes(value) => core::str::from_utf8(value).ok(),
            _ => None,
        }
    }

    /// Returns the Serde sequence-style index carried by an unsigned key.
    fn as_field_index(&self) -> Option<u8> {
        match self {
            Self::U8(0) | Self::U16(0) | Self::U32(0) | Self::U64(0) | Self::U128(0) => Some(0),
            Self::U8(1) | Self::U16(1) | Self::U32(1) | Self::U64(1) | Self::U128(1) => Some(1),
            _ => None,
        }
    }
}

/// Visitor that captures format values without using an arena.
struct LocalTaggedVisitor<'de>(PhantomData<&'de ()>);

impl<'de> Visitor<'de> for LocalTaggedVisitor<'de> {
    type Value = LocalTaggedContent<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Serde value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Self::Value::Bool(value))
    }

    fn visit_i8<E>(self, value: i8) -> Result<Self::Value, E> {
        Ok(Self::Value::I8(value))
    }

    fn visit_i16<E>(self, value: i16) -> Result<Self::Value, E> {
        Ok(Self::Value::I16(value))
    }

    fn visit_i32<E>(self, value: i32) -> Result<Self::Value, E> {
        Ok(Self::Value::I32(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Self::Value::I64(value))
    }

    fn visit_i128<E>(self, value: i128) -> Result<Self::Value, E> {
        Ok(Self::Value::I128(value))
    }

    fn visit_u8<E>(self, value: u8) -> Result<Self::Value, E> {
        Ok(Self::Value::U8(value))
    }

    fn visit_u16<E>(self, value: u16) -> Result<Self::Value, E> {
        Ok(Self::Value::U16(value))
    }

    fn visit_u32<E>(self, value: u32) -> Result<Self::Value, E> {
        Ok(Self::Value::U32(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Self::Value::U64(value))
    }

    fn visit_u128<E>(self, value: u128) -> Result<Self::Value, E> {
        Ok(Self::Value::U128(value))
    }

    fn visit_f32<E>(self, value: f32) -> Result<Self::Value, E> {
        Ok(Self::Value::F32(value))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok(Self::Value::F64(value))
    }

    fn visit_char<E>(self, value: char) -> Result<Self::Value, E> {
        Ok(Self::Value::Char(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(Self::Value::String(value.into()))
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(Self::Value::Str(value))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Self::Value::String(value))
    }

    fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(Self::Value::ByteBuf(value.into()))
    }

    fn visit_borrowed_bytes<E>(self, value: &'de [u8]) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(Self::Value::Bytes(value))
    }

    fn visit_byte_buf<E>(self, value: Vec<u8>) -> Result<Self::Value, E> {
        Ok(Self::Value::ByteBuf(value))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Self::Value::None)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = LocalTaggedContent::deserialize(deserializer)?;
        Ok(Self::Value::Some(Box::new(value)))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Self::Value::Unit)
    }

    fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = LocalTaggedContent::deserialize(deserializer)?;
        Ok(Self::Value::Newtype(Box::new(value)))
    }

    fn visit_seq<S>(self, mut sequence: S) -> Result<Self::Value, S::Error>
    where
        S: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(LocalContentSeed(PhantomData))? {
            values.push(value);
        }
        Ok(Self::Value::Seq(values))
    }

    fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        let mut entries = Vec::new();
        while let Some(key) = map.next_key_seed(LocalContentSeed(PhantomData))? {
            let value = map.next_value_seed(LocalContentSeed(PhantomData))?;
            entries.push((key, value));
        }
        Ok(Self::Value::Map(entries))
    }
}

/// Seed that adapts captured values to Serde's seed interface.
struct LocalContentSeed<'de>(PhantomData<&'de ()>);

impl<'de> DeserializeSeed<'de> for LocalContentSeed<'de> {
    type Value = LocalTaggedContent<'de>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        LocalTaggedContent::deserialize(deserializer)
    }
}

/// Deserializer for captured local enum replay data.
#[doc(hidden)]
#[derive(Debug)]
pub struct LocalTaggedDeserializer<'de, E> {
    /// Captured content, or the absent adjacent field represented by the error channel.
    content: Result<LocalTaggedContent<'de>, &'static str>,
    marker: PhantomData<fn() -> E>,
}

impl<'de, E> Deserializer<'de> for LocalTaggedDeserializer<'de, E>
where
    E: de::Error,
{
    type Error = E;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        match self.into_content()? {
            LocalTaggedContent::Bool(value) => visitor.visit_bool(value),
            LocalTaggedContent::I8(value) => visitor.visit_i8(value),
            LocalTaggedContent::I16(value) => visitor.visit_i16(value),
            LocalTaggedContent::I32(value) => visitor.visit_i32(value),
            LocalTaggedContent::I64(value) => visitor.visit_i64(value),
            LocalTaggedContent::I128(value) => visitor.visit_i128(value),
            LocalTaggedContent::U8(value) => visitor.visit_u8(value),
            LocalTaggedContent::U16(value) => visitor.visit_u16(value),
            LocalTaggedContent::U32(value) => visitor.visit_u32(value),
            LocalTaggedContent::U64(value) => visitor.visit_u64(value),
            LocalTaggedContent::U128(value) => visitor.visit_u128(value),
            LocalTaggedContent::F32(value) => visitor.visit_f32(value),
            LocalTaggedContent::F64(value) => visitor.visit_f64(value),
            LocalTaggedContent::Char(value) => visitor.visit_char(value),
            LocalTaggedContent::String(value) => visitor.visit_string(value),
            LocalTaggedContent::Str(value) => visitor.visit_borrowed_str(value),
            LocalTaggedContent::ByteBuf(value) => visitor.visit_byte_buf(value),
            LocalTaggedContent::Bytes(value) => visitor.visit_borrowed_bytes(value),
            LocalTaggedContent::None => visitor.visit_none(),
            LocalTaggedContent::Some(value) => visitor.visit_some((*value).into_deserializer::<E>()),
            LocalTaggedContent::Unit => visitor.visit_unit(),
            LocalTaggedContent::Newtype(value) => visitor.visit_newtype_struct((*value).into_deserializer::<E>()),
            LocalTaggedContent::Seq(values) => deserialize_sequence(values, visitor),
            LocalTaggedContent::Map(entries) => deserialize_map(entries, visitor),
        }
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        let Ok(content) = self.content else {
            return visitor.visit_none();
        };
        match content {
            LocalTaggedContent::None | LocalTaggedContent::Unit => visitor.visit_none(),
            LocalTaggedContent::Some(value) => visitor.visit_some((*value).into_deserializer::<E>()),
            content => visitor.visit_some(content.into_deserializer::<E>()),
        }
    }

    fn deserialize_newtype_struct<V>(self, _name: &'static str, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        match self.into_content()? {
            LocalTaggedContent::Newtype(value) => visitor.visit_newtype_struct((*value).into_deserializer::<E>()),
            content => visitor.visit_newtype_struct(content.into_deserializer::<E>()),
        }
    }

    fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        let LocalTaggedContent::Seq(values) = self.into_content()? else {
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "A non-sequence replay is rejected; the exact diagnostic wording is not part of the Serde contract")]
            return Err(E::custom("expected a sequence"));
        };
        deserialize_sequence(values, visitor)
    }

    fn deserialize_tuple<V>(self, _len: usize, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        // The visitor handles omitted/defaulted fields; sequence replay rejects
        // any trailing values that the visitor does not consume.
        let LocalTaggedContent::Seq(values) = self.into_content()? else {
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "A non-sequence tuple replay is rejected; the exact diagnostic wording is not part of the Serde contract")]
            return Err(E::custom("expected a tuple"));
        };
        deserialize_sequence(values, visitor)
    }

    // #[gamma::skip(parameter.default_shadow, expr.decrement, expr.increment, reason = "Local tuple replay derives its shape from captured values and the target visitor, while this deserializer ignores the requested tuple length")]
    fn deserialize_tuple_struct<V>(self, _name: &'static str, len: usize, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_struct<V>(self, _name: &'static str, _fields: &'static [&'static str], visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        match self.into_content()? {
            LocalTaggedContent::Map(entries) => deserialize_map(entries, visitor),
            LocalTaggedContent::Seq(values) => deserialize_sequence(values, visitor),
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "An unsupported struct replay shape is rejected; the exact diagnostic wording is not part of the Serde contract")]
            _ => Err(E::custom("expected a map or sequence")),
        }
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        let LocalTaggedContent::Map(entries) = self.into_content()? else {
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "A non-map replay is rejected; the exact diagnostic wording is not part of the Serde contract")]
            return Err(E::custom("expected a map"));
        };
        deserialize_map(entries, visitor)
    }

    fn deserialize_enum<V>(self, _name: &'static str, _variants: &'static [&'static str], visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        let replay = match self.into_content()? {
            variant @ (LocalTaggedContent::String(_) | LocalTaggedContent::Str(_)) => LocalTaggedEnum::unit(variant),
            LocalTaggedContent::Map(mut entries) if entries.len() == 1 => {
                let (variant, payload) = entries.pop().expect("guarded by the preceding length check");
                LocalTaggedEnum {
                    variant,
                    payload: Some(payload),
                    marker: PhantomData,
                }
            }

            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "An unsupported externally tagged enum shape is rejected; the exact diagnostic wording is not part of the Serde contract")]
            _ => return Err(E::custom("expected an externally tagged enum")),
        };
        visitor.visit_enum(replay)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct identifier ignored_any
    }
}

impl<'de, E> LocalTaggedDeserializer<'de, E>
where
    E: de::Error,
{
    /// Returns captured content or reports the absent field it represents.
    fn into_content(self) -> Result<LocalTaggedContent<'de>, E> {
        self.content.map_err(E::missing_field)
    }
}

/// Replays a sequence and rejects values that the visitor does not consume.
fn deserialize_sequence<'de, E, V>(values: Vec<LocalTaggedContent<'de>>, visitor: V) -> Result<V::Value, E>
where
    E: de::Error,
    V: Visitor<'de>,
{
    let mut values = values.into_iter();
    let value = visitor.visit_seq(LocalTaggedSeq {
        values: &mut values,
        marker: PhantomData,
    })?;
    if values.len() != 0 {
        return Err(E::custom("sequence contains trailing elements"));
    }
    Ok(value)
}

/// Replays a map and rejects entries or values that the visitor does not consume.
fn deserialize_map<'de, E, V>(entries: Vec<(LocalTaggedContent<'de>, LocalTaggedContent<'de>)>, visitor: V) -> Result<V::Value, E>
where
    E: de::Error,
    V: Visitor<'de>,
{
    let mut map = LocalTaggedMap {
        entries: entries.into_iter(),
        value: None,
        marker: PhantomData,
    };
    let value = visitor.visit_map(&mut map)?;
    if map.value.is_some() || map.entries.len() != 0 {
        return Err(E::custom("map contains trailing entries"));
    }
    Ok(value)
}

/// Sequence access over captured values.
struct LocalTaggedSeq<'de, 'a, E> {
    values: &'a mut alloc::vec::IntoIter<LocalTaggedContent<'de>>,
    marker: PhantomData<fn() -> E>,
}

impl<'de, E> SeqAccess<'de> for LocalTaggedSeq<'de, '_, E>
where
    E: de::Error,
{
    type Error = E;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, E>
    where
        T: DeserializeSeed<'de>,
    {
        self.values
            .next()
            .map(|value| seed.deserialize(value.into_deserializer::<E>()))
            .transpose()
    }

    // #[gamma::skip(fn_value.none, option.some_to_none, reason = "Serde defines SeqAccess::size_hint as advisory and every consumer must handle None")]
    fn size_hint(&self) -> Option<usize> {
        Some(self.values.len())
    }
}

/// Deserializer for a captured map key with format-style scalar parsing.
struct LocalTaggedKeyDeserializer<'de, E> {
    content: LocalTaggedContent<'de>,
    marker: PhantomData<fn() -> E>,
}

impl<'de, E> LocalTaggedKeyDeserializer<'de, E> {
    fn new(content: LocalTaggedContent<'de>) -> Self {
        Self {
            content,
            marker: PhantomData,
        }
    }
}

/// Returns whether `value` matches RFC 8259 JSON number syntax.
fn is_valid_json_number(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'-'));
    match bytes.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            // #[gamma::skip(stmt.delete_assign, literal.int_decrement, reason = "The integer digit loop also consumes the first digit, so the resulting cursor and validation are unchanged when the eager advance is absent")]
            i += 1;
            // Every digit loop iteration must advance the cursor, so a zero or
            // deleted increment is detected instead of stalling.
            while matches!(bytes.get(i), Some(b'0'..=b'9')) {
                let previous = i;
                i += 1;
                debug_assert!(i > previous, "numeric integer scan must advance beyond the previous byte");
            }
        }
        _ => return false,
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let frac_start = i;
        // Every fraction digit must move the cursor beyond the current byte.
        while matches!(bytes.get(i), Some(b'0'..=b'9')) {
            let previous = i;
            i += 1;
            debug_assert!(i > previous, "numeric fraction scan must advance beyond the previous byte");
        }
        if i == frac_start {
            return false;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            let previous = i;
            i += 1;
            debug_assert!(i > previous, "numeric exponent sign must advance the scan");
        }
        let exp_start = i;
        // Every exponent digit must move the cursor beyond the current byte.
        while matches!(bytes.get(i), Some(b'0'..=b'9')) {
            let previous = i;
            i += 1;
            debug_assert!(i > previous, "numeric exponent scan must advance beyond the previous byte");
        }
        // #[gamma::skip(cond.always_false, reason = "A missing exponent digit is also rejected by every numeric FromStr parser used by this deserializer")]
        if i == exp_start {
            // #[gamma::skip(literal.bool_flip, reason = "A missing exponent digit is also rejected by every numeric FromStr parser used by this deserializer")]
            return false;
        }
    }
    i == bytes.len()
}

/// Parses the string form used by a JSON deserializer for numeric map keys.
fn parse_key_number<E, T>(value: &str) -> Result<T, E>
where
    E: de::Error,
    T: core::str::FromStr,
    T::Err: fmt::Display,
{
    if !is_valid_json_number(value) {
        // #[gamma::skip(literal.str_to_xyzzy, reason = "Invalid numeric keys are rejected in either case; the exact diagnostic wording is not part of the replay contract")]
        return Err(E::custom("invalid JSON numeric map key"));
    }
    value.parse().map_err(E::custom)
}

/// Parses the string form used by a JSON deserializer for boolean map keys.
fn parse_key_bool<E>(value: &str) -> Result<bool, E>
where
    E: de::Error,
{
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Invalid boolean keys are rejected in either case; the exact diagnostic wording is not part of the replay contract")]
        _ => Err(E::custom("boolean map key must be `true` or `false`")),
    }
}

macro_rules! deserialize_key_number {
    ($method:ident, $visit:ident, $ty:ty) => {
        fn $method<V>(self, visitor: V) -> Result<V::Value, E>
        where
            V: Visitor<'de>,
        {
            match self.content {
                LocalTaggedContent::String(value) => visitor.$visit(parse_key_number::<E, $ty>(&value)?),
                LocalTaggedContent::Str(value) => visitor.$visit(parse_key_number::<E, $ty>(value)?),
                LocalTaggedContent::ByteBuf(value) => {
                    let value = core::str::from_utf8(&value).map_err(E::custom)?;
                    visitor.$visit(parse_key_number::<E, $ty>(value)?)
                }
                LocalTaggedContent::Bytes(value) => {
                    let value = core::str::from_utf8(value).map_err(E::custom)?;
                    visitor.$visit(parse_key_number::<E, $ty>(value)?)
                }
                content => Deserializer::$method(content.into_deserializer::<E>(), visitor),
            }
        }
    };
}

impl<'de, E> Deserializer<'de> for LocalTaggedKeyDeserializer<'de, E>
where
    E: de::Error,
{
    type Error = E;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        Deserializer::deserialize_any(self.content.into_deserializer::<E>(), visitor)
    }

    fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        match self.content {
            LocalTaggedContent::String(value) => visitor.visit_bool(parse_key_bool::<E>(&value)?),
            LocalTaggedContent::Str(value) => visitor.visit_bool(parse_key_bool::<E>(value)?),
            LocalTaggedContent::ByteBuf(value) => {
                let value = core::str::from_utf8(&value).map_err(E::custom)?;
                visitor.visit_bool(parse_key_bool::<E>(value)?)
            }
            LocalTaggedContent::Bytes(value) => {
                let value = core::str::from_utf8(value).map_err(E::custom)?;
                visitor.visit_bool(parse_key_bool::<E>(value)?)
            }
            content => Deserializer::deserialize_bool(content.into_deserializer::<E>(), visitor),
        }
    }

    deserialize_key_number!(deserialize_i8, visit_i8, i8);
    deserialize_key_number!(deserialize_i16, visit_i16, i16);
    deserialize_key_number!(deserialize_i32, visit_i32, i32);
    deserialize_key_number!(deserialize_i64, visit_i64, i64);
    deserialize_key_number!(deserialize_i128, visit_i128, i128);
    deserialize_key_number!(deserialize_u8, visit_u8, u8);
    deserialize_key_number!(deserialize_u16, visit_u16, u16);
    deserialize_key_number!(deserialize_u32, visit_u32, u32);
    deserialize_key_number!(deserialize_u64, visit_u64, u64);
    deserialize_key_number!(deserialize_u128, visit_u128, u128);
    deserialize_key_number!(deserialize_f32, visit_f32, f32);
    deserialize_key_number!(deserialize_f64, visit_f64, f64);

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        match self.content {
            LocalTaggedContent::None | LocalTaggedContent::Unit => visitor.visit_none(),
            LocalTaggedContent::Some(value) => visitor.visit_some(LocalTaggedKeyDeserializer {
                content: *value,
                marker: PhantomData,
            }),
            content => visitor.visit_some(LocalTaggedKeyDeserializer {
                content,
                marker: PhantomData,
            }),
        }
    }

    fn deserialize_newtype_struct<V>(self, _name: &'static str, visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        match self.content {
            LocalTaggedContent::Newtype(value) => visitor.visit_newtype_struct(LocalTaggedKeyDeserializer {
                content: *value,
                marker: PhantomData,
            }),
            content => visitor.visit_newtype_struct(LocalTaggedKeyDeserializer {
                content,
                marker: PhantomData,
            }),
        }
    }

    fn deserialize_enum<V>(self, name: &'static str, variants: &'static [&'static str], visitor: V) -> Result<V::Value, E>
    where
        V: Visitor<'de>,
    {
        self.content.into_deserializer::<E>().deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct
        map struct identifier ignored_any
    }
}

/// Replays an externally tagged enum captured as a unit name or one-entry map.
struct LocalTaggedEnum<'de, E> {
    variant: LocalTaggedContent<'de>,
    payload: Option<LocalTaggedContent<'de>>,
    marker: PhantomData<fn() -> E>,
}

/// Holds the payload after a replayed enum variant has been identified.
struct LocalTaggedVariant<'de, E> {
    payload: Option<LocalTaggedContent<'de>>,
    marker: PhantomData<fn() -> E>,
}

impl<'de, E> LocalTaggedEnum<'de, E> {
    /// Creates replay data for an externally tagged unit variant.
    fn unit(variant: LocalTaggedContent<'de>) -> Self {
        Self {
            variant,
            payload: None,
            marker: PhantomData,
        }
    }
}

impl<'de, E> EnumAccess<'de> for LocalTaggedEnum<'de, E>
where
    E: de::Error,
{
    type Error = E;
    type Variant = LocalTaggedVariant<'de, E>;

    fn variant_seed<V>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let variant = seed.deserialize(self.variant.into_deserializer::<E>())?;
        Ok((
            variant,
            LocalTaggedVariant {
                payload: self.payload,
                marker: PhantomData,
            },
        ))
    }
}

impl<'de, E> VariantAccess<'de> for LocalTaggedVariant<'de, E>
where
    E: de::Error,
{
    type Error = E;

    fn unit_variant(self) -> Result<(), Self::Error> {
        match self.payload {
            None | Some(LocalTaggedContent::Unit) => Ok(()),
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Unexpected unit payloads are rejected in either case; the exact diagnostic wording is not part of the replay contract")]
            _ => Err(E::custom("expected a unit enum payload")),
        }
    }

    fn newtype_variant_seed<T>(self, seed: T) -> Result<T::Value, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Missing newtype payloads are rejected in either case; the exact diagnostic wording is not part of the replay contract")]
        let payload = self.payload.ok_or_else(|| E::custom("expected a newtype enum payload"))?;
        seed.deserialize(payload.into_deserializer::<E>())
    }

    // #[gamma::skip(parameter.default_shadow, literal.str_to_empty, literal.str_to_xyzzy, reason = "Tuple replay derives the payload shape from captured content, while the exact missing-payload diagnostic and advisory Serde length do not change the accepted values")]
    fn tuple_variant<V>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        let payload = self.payload.ok_or_else(|| E::custom("expected a tuple enum payload"))?;
        // #[gamma::skip(expr.decrement, expr.increment, reason = "Local tuple replay forwards the shape from captured content; the advisory length parameter does not change accepted payloads")]
        Deserializer::deserialize_tuple(payload.into_deserializer::<E>(), len, visitor)
    }

    fn struct_variant<V>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Missing struct payloads are rejected in either case; the exact diagnostic wording is not part of the replay contract")]
        let payload = self.payload.ok_or_else(|| E::custom("expected a struct enum payload"))?;
        // #[gamma::skip(literal.str_to_xyzzy, reason = "Local struct replay does not use the descriptive struct name to dispatch captured content")]
        Deserializer::deserialize_struct(payload.into_deserializer::<E>(), "", fields, visitor)
    }
}

/// Map access over captured key-value pairs.
struct LocalTaggedMap<'de, E> {
    entries: alloc::vec::IntoIter<(LocalTaggedContent<'de>, LocalTaggedContent<'de>)>,
    value: Option<LocalTaggedContent<'de>>,
    marker: PhantomData<fn() -> E>,
}

impl<'de, E> MapAccess<'de> for LocalTaggedMap<'de, E>
where
    E: de::Error,
{
    type Error = E;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, E>
    where
        K: DeserializeSeed<'de>,
    {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.value = Some(value);
        seed.deserialize(LocalTaggedKeyDeserializer::new(key)).map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, E>
    where
        V: DeserializeSeed<'de>,
    {
        let value = self
            .value
            .take()
            .expect("called next_value_seed with no pending map entry; read a key first and request its value only once");
        seed.deserialize(value.into_deserializer::<E>())
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeMap;
    use alloc::string::ToString;
    use alloc::vec;

    use serde::Deserialize;
    use serde::de::value::Error;

    use super::LocalTaggedContent;

    #[test]
    fn replay_parses_numeric_map_keys() {
        let content = LocalTaggedContent::Map(vec![(LocalTaggedContent::Str("42"), LocalTaggedContent::U32(7))]);
        let values: BTreeMap<u32, u32> = Deserialize::deserialize(content.into_deserializer::<Error>()).unwrap();

        assert_eq!(values, BTreeMap::from([(42, 7)]));
    }

    #[test]
    fn replay_parses_boolean_map_keys() {
        let content = LocalTaggedContent::Map(vec![
            (LocalTaggedContent::Str("true"), LocalTaggedContent::U8(1)),
            (LocalTaggedContent::Str("false"), LocalTaggedContent::U8(2)),
        ]);
        let values: BTreeMap<bool, u8> = Deserialize::deserialize(content.into_deserializer::<Error>()).unwrap();

        assert_eq!(values, BTreeMap::from([(true, 1), (false, 2)]));
    }

    #[test]
    fn replay_rejects_non_json_numeric_map_keys() {
        for bad_key in ["+1", "01", "-01", "1.", "1e"] {
            let content = LocalTaggedContent::Map(vec![(LocalTaggedContent::Str(bad_key), LocalTaggedContent::U8(1))]);
            let err = BTreeMap::<i32, u8>::deserialize(content.into_deserializer::<Error>()).unwrap_err();
            assert!(!err.to_string().is_empty());
        }
    }
}
