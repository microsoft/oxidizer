// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use std::fmt;
use std::{mem, str};

use coseva_unsafe::bytes::borrow_utf8;
use serde::de::{self, IntoDeserializer as _};

use crate::field_ends::EndpointNullFlags;
use crate::from_bytes::{
    parse_f32, parse_f64, parse_i8, parse_i16, parse_i32, parse_i64, parse_i128, parse_u8, parse_u16, parse_u32, parse_u64, parse_u128,
};
use crate::record::SpanNullFlags;
use crate::serde::{StructCache, parse_error, utf8_error};
use crate::{ByteRecord, Error, ErrorKind, Record};

/// Source of per-field explicit-NULL flags.
trait NullSource {
    fn next_null(&mut self) -> bool;
    fn nth_null(&mut self, n: usize) -> bool;
    fn peek_null(&self) -> bool;
}

/// Zero-sized NULL source for ordinary CSV records with no explicit NULLs.
#[derive(Clone, Copy)]
pub(super) struct NoNulls;

impl NullSource for NoNulls {
    fn next_null(&mut self) -> bool {
        false
    }

    fn nth_null(&mut self, _n: usize) -> bool {
        false
    }

    fn peek_null(&self) -> bool {
        false
    }
}

/// Explicit-NULL flag source paired with a field-byte iterator.
///
/// `Endpoints` and `Spans` supply real flags from a NULL-aware
/// [`ByteRecord`] or [`Record`]. The deserializer uses them to distinguish an
/// explicit NULL from a present-but-empty field.
enum FieldNulls<'de> {
    #[cfg(test)]
    Disabled,
    Endpoints(EndpointNullFlags<'de>),
    Spans(SpanNullFlags<'de>),
}

#[cfg(test)]
impl FieldNulls<'_> {
    fn next(&mut self) -> bool {
        self.next_null()
    }

    fn peek(&self) -> bool {
        self.peek_null()
    }
}

impl NullSource for FieldNulls<'_> {
    #[inline]
    fn next_null(&mut self) -> bool {
        match self {
            #[cfg(test)]
            Self::Disabled => false,
            Self::Endpoints(flags) => flags.next().unwrap_or_default(),
            Self::Spans(flags) => flags.next().unwrap_or_default(),
        }
    }

    #[inline]
    fn nth_null(&mut self, n: usize) -> bool {
        match self {
            #[cfg(test)]
            Self::Disabled => false,
            Self::Endpoints(flags) => flags.nth(n).unwrap_or_default(),
            Self::Spans(flags) => flags.nth(n).unwrap_or_default(),
        }
    }

    /// Whether the next field is an explicit NULL, without consuming it.
    ///
    /// Both flag iterators are cheap `slice::Iter` wrappers, so cloning one to
    /// look ahead costs nothing and keeps the real iterator untouched.
    #[inline]
    fn peek_null(&self) -> bool {
        match self {
            #[cfg(test)]
            Self::Disabled => false,
            Self::Endpoints(flags) => flags.clone().next().unwrap_or_default(),
            Self::Spans(flags) => flags.clone().next().unwrap_or_default(),
        }
    }
}

/// Field-byte iterator paired with its explicit-NULL flags.
///
/// Yields `(bytes, is_null)` so downstream field deserializers can preserve
/// the distinction between an explicit NULL and a present, empty field
/// without allocating.
struct NullableFields<F, N> {
    fields: F,
    nulls: N,
}

impl<'de, F, N> Iterator for NullableFields<F, N>
where
    F: Iterator<Item = &'de [u8]>,
    N: NullSource,
{
    type Item = (&'de [u8], bool);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.fields.next()?;
        Some((bytes, self.nulls.next_null()))
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let bytes = self.fields.nth(n)?;
        Some((bytes, self.nulls.nth_null(n)))
    }

    // Pairing each field with its NULL flag does not change how many items
    // remain, so the inner iterator's hint carries over unchanged. Serde reaches
    // this through `ExactSizeIterator::len`, whose default implementation
    // asserts the hint is exact and panics otherwise.
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.fields.size_hint()
    }
}

impl<'de, F, N> ExactSizeIterator for NullableFields<F, N>
where
    F: ExactSizeIterator<Item = &'de [u8]>,
    N: NullSource,
{
}

/// Record-level Serde deserializer.
pub(super) struct CsvDeserializer<'de, F, N = NoNulls> {
    fields: NullableFields<F, N>,
    headers: Option<&'de StructCache>,
}

/// Create a NULL-aware deserializer directly from a [`ByteRecord`].
pub(super) fn for_null_aware_byte_record<'de>(
    record: &'de ByteRecord,
    headers: Option<&'de StructCache>,
) -> impl de::Deserializer<'de, Error = Error> {
    CsvDeserializer::new_null_aware(record.iter(), FieldNulls::Endpoints(record.null_flags()), headers)
}

/// Create a NULL-aware deserializer directly from a lending [`Record`].
pub(super) fn for_null_aware_record<'de>(
    record: &Record<'de>,
    headers: Option<&'de StructCache>,
) -> impl de::Deserializer<'de, Error = Error> + use<'de> {
    CsvDeserializer::new_null_aware(record.iter(), FieldNulls::Spans(record.null_flags()), headers)
}

impl<'de, F> CsvDeserializer<'de, F, NoNulls> {
    /// Create a record-level deserializer without per-field NULL flags.
    pub(super) const fn new(fields: F, headers: Option<&'de StructCache>) -> Self {
        Self {
            fields: NullableFields { fields, nulls: NoNulls },
            headers,
        }
    }
}

impl<'de, F, N> CsvDeserializer<'de, F, N> {
    /// Create a record-level deserializer with explicit per-field NULL flags.
    const fn new_null_aware(fields: F, nulls: N, headers: Option<&'de StructCache>) -> Self {
        Self {
            fields: NullableFields { fields, nulls },
            headers,
        }
    }

    /// Return the single field of a one-field record. Returns
    /// [`ErrorKind::FieldCountMismatch`] at the second field when there are
    /// more, just like a one-element tuple.
    fn only_field(mut self) -> Result<FieldDeserializer<'de>, Error>
    where
        F: ExactSizeIterator<Item = &'de [u8]>,
        N: NullSource,
    {
        let actual = self.fields.len();
        if actual > 1 {
            return Err(Error::field(ErrorKind::FieldCountMismatch { expected: 1, actual }, 1, None));
        }
        Ok(match self.fields.next() {
            Some((bytes, null)) => FieldDeserializer::present(
                bytes,
                // #[gamma::skip(bool_expr.negate, tag = "equivalent", reason = "only_field feeds scalar and enum methods, none of which reads the NULL flag; record-level deserialize_option handles NULL before this helper")]
                null,
            ),
            None => FieldDeserializer::missing(),
        })
    }
}

/// Forward a method that only takes `visitor` to the only field of the record.
macro_rules! forward_scalar_to_only {
    ($($method:ident)*) => {
        $(
            fn $method<V: de::Visitor<'de>>(self, visitor: V)
                -> Result<V::Value, Error>
            {
                self.only_field()?.$method(visitor)
            }
        )*
    };
}

impl<'de, F, N> de::Deserializer<'de> for CsvDeserializer<'de, F, N>
where
    F: ExactSizeIterator<Item = &'de [u8]>,
    N: NullSource,
{
    type Error = Error;

    /// With headers, the record is a map keyed by header, like
    /// [`deserialize_map`](de::Deserializer::deserialize_map). Untagged and
    /// internally tagged enums reach their fields through this path. Without
    /// headers, it is a sequence of every field.
    fn deserialize_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.headers {
            Some(cache) => {
                reject_repeated_header(cache)?;
                visit_header_map(cache, self.fields, visitor)
            }
            None => visit_every_field(self.fields, visitor),
        }
    }

    forward_scalar_to_only!(
        deserialize_bool
        deserialize_i8
        deserialize_i16
        deserialize_i32
        deserialize_i64
        deserialize_i128
        deserialize_u8
        deserialize_u16
        deserialize_u32
        deserialize_u64
        deserialize_u128
        deserialize_f32
        deserialize_f64
        deserialize_char
        deserialize_str
        deserialize_string
        deserialize_bytes
        deserialize_byte_buf
        deserialize_identifier
    );

    /// A record with no fields deserializes as `None`.
    ///
    /// A single-field record *is* the value being described, so an explicit
    /// NULL in that field makes the whole record `None`. This matches the
    /// field-level rule. Wider records are always `Some` because the value
    /// spans them and no single field decides its presence.
    fn deserialize_option<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let len = self.fields.len();
        if len == 0 || (len == 1 && self.fields.nulls.peek_null()) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    /// A unit value carries no field, so it ignores the record, as
    /// [`de::IgnoredAny`] does.
    fn deserialize_unit<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: de::Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: de::Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visit_every_field(self.fields, visitor)
    }

    fn deserialize_tuple<V: de::Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, Error> {
        visit_every_field(self.fields, visitor)
    }

    fn deserialize_tuple_struct<V: de::Visitor<'de>>(self, _name: &'static str, _len: usize, visitor: V) -> Result<V::Value, Error> {
        visit_every_field(self.fields, visitor)
    }

    fn deserialize_map<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.headers {
            Some(cache) => {
                reject_repeated_header(cache)?;
                visit_header_map(cache, self.fields, visitor)
            }
            None => Err(Error::detailed(
                ErrorKind::Serde,
                "cannot deserialize a map from a CSV record without headers; \
                 set ParseOptions::headers and deserialize through the parser, \
                 for example with Line::deserialized",
            )),
        }
    }

    #[inline]
    fn deserialize_struct<V: de::Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.headers {
            Some(cache) => visit_header_map(cache, self.fields, visitor),
            None => visit_every_field(self.fields, visitor),
        }
    }

    fn deserialize_enum<V: de::Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.only_field()?.deserialize_enum(name, variants, visitor)
    }

    fn deserialize_ignored_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }
}

/// Reject ambiguous header names even when a short row omits their values.
fn reject_repeated_header(cache: &StructCache) -> Result<(), Error> {
    match cache.first_repeated_column() {
        Some(column) => {
            let name = cache.name(column).unwrap_or(
                // #[gamma::skip(literal.str_to_xyzzy, tag = "equivalent", reason = "first_repeated_column derives its index by enumerating this same validated names prefix, so name(column) is always Some")]
                "",
            );
            Err(Error::field(ErrorKind::DuplicateHeader, column, None).with_field_name(name.to_owned()))
        }
        _ => Ok(()),
    }
}

#[cold]
#[inline(never)]
fn missing_field_error() -> Error {
    Error::detailed(ErrorKind::Serde, "required CSV field is absent")
}

#[cold]
#[inline(never)]
fn invalid_bool_error() -> Error {
    Error::detailed(ErrorKind::Serde, "expected \"true\", \"false\", \"1\", or \"0\"")
}

#[cold]
#[inline(never)]
fn annotate_seq_error(index: usize, error: Error) -> Error {
    error.with_field_index(index)
}

#[cold]
#[inline(never)]
fn annotate_map_error(cache: &StructCache, index: usize, has_key: bool, error: Error) -> Error {
    let error = error.with_field_index(index);
    if has_key && let Some(name) = cache.name(index) {
        return error.with_field_name(name.to_owned());
    }
    error
}

#[cold]
#[inline(never)]
fn trailing_fields_error(columns: usize, trailing: usize) -> Error {
    Error::field(
        ErrorKind::FieldCountMismatch {
            expected: columns,
            actual: columns + trailing,
        },
        columns,
        None,
    )
}

#[cold]
#[inline(never)]
fn invalid_header_utf8_error(column: usize, error: str::Utf8Error) -> Error {
    Error::serde_source(format!("CSV header column {column} is not valid UTF-8: {error}"), error).with_field_index(column)
}

/// Field-level Serde deserializer for a single raw byte slice.
struct FieldDeserializer<'de> {
    bytes: &'de [u8],
    present: bool,
    /// Whether the source record marked this field as an explicit NULL.
    ///
    /// Always `false` for non-NULL-aware sources, where an empty field is
    /// present data, not `None`.
    null: bool,
}

impl<'de> FieldDeserializer<'de> {
    #[inline]
    const fn present(bytes: &'de [u8], null: bool) -> Self {
        Self {
            bytes,
            present: true,
            null,
        }
    }

    #[inline]
    const fn missing() -> Self {
        Self {
            bytes: b"",
            present: false,
            null: false,
        }
    }

    #[inline]
    fn require(self) -> Result<&'de [u8], Error> {
        if self.present { Ok(self.bytes) } else { Err(missing_field_error()) }
    }
}

/// Cold fallback that validates UTF-8 and delegates to [`str::FromStr`].
///
/// Used whenever the byte-first numeric fast paths (`parse_i*`, `parse_u*`,
/// `parse_f32`, `parse_f64`) reject a field, including non-finite float spellings
/// handled by `FromStr`, so error messages stay identical to the UTF-8 path.
#[cold]
#[inline(never)]
fn parse_numeric_slow<T>(bytes: &[u8], ty: &'static str) -> Result<T, Error>
where
    T: str::FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let s = borrow_utf8(bytes).map_err(utf8_error)?;
    s.parse().map_err(|e| parse_error(ty, e))
}

/// Parse a numeric primitive straight from the raw bytes of the field.
///
/// Integers and finite floats are parsed directly from bytes without UTF-8
/// validation on the happy path (see [`parse_f32`] and [`parse_f64`] for float
/// parsing). Any rejection falls back to [`parse_numeric_slow`], which handles
/// remaining `FromStr` spellings and reproduces the UTF-8 error diagnostics.
macro_rules! impl_field_number {
    ($method:ident, $visit:ident, $ty:ty, $parse:ident) => {
        #[inline]
        fn $method<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            let bytes = self.require()?;
            let n: $ty = match $parse(bytes) {
                Ok(value) => value,
                Err(_error) => parse_numeric_slow(bytes, stringify!($ty))?,
            };
            visitor.$visit(n)
        }
    };
}

impl<'de> de::Deserializer<'de> for FieldDeserializer<'de> {
    type Error = Error;

    /// Returns raw borrowed `&str` for valid UTF-8, or `&[u8]` otherwise.
    ///
    /// No type inference runs. The value always returns as-is.
    fn deserialize_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let bytes = self.require()?;
        match borrow_utf8(bytes) {
            Ok(s) => visitor.visit_borrowed_str(s),
            Err(_) => visitor.visit_borrowed_bytes(bytes),
        }
    }

    #[inline]
    fn deserialize_bool<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.require()? {
            b"true" | b"1" => visitor.visit_bool(true),
            b"false" | b"0" => visitor.visit_bool(false),
            _ => Err(invalid_bool_error()),
        }
    }

    impl_field_number!(deserialize_i8, visit_i8, i8, parse_i8);
    impl_field_number!(deserialize_i16, visit_i16, i16, parse_i16);
    impl_field_number!(deserialize_i32, visit_i32, i32, parse_i32);
    impl_field_number!(deserialize_i64, visit_i64, i64, parse_i64);
    impl_field_number!(deserialize_i128, visit_i128, i128, parse_i128);
    impl_field_number!(deserialize_u8, visit_u8, u8, parse_u8);
    impl_field_number!(deserialize_u16, visit_u16, u16, parse_u16);
    impl_field_number!(deserialize_u32, visit_u32, u32, parse_u32);
    impl_field_number!(deserialize_u64, visit_u64, u64, parse_u64);
    impl_field_number!(deserialize_u128, visit_u128, u128, parse_u128);
    impl_field_number!(deserialize_f32, visit_f32, f32, parse_f32);
    impl_field_number!(deserialize_f64, visit_f64, f64, parse_f64);

    fn deserialize_char<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let s = borrow_utf8(self.require()?).map_err(utf8_error)?;
        let mut chars = s.chars();
        let c = chars
            .next()
            .ok_or_else(|| Error::detailed(ErrorKind::Serde, "expected a single character, got an empty field"))?;
        if chars.next().is_some() {
            return Err(Error::detailed(ErrorKind::Serde, "expected a single character, got more than one"));
        }
        visitor.visit_char(c)
    }

    #[inline]
    fn deserialize_str<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let s = borrow_utf8(self.require()?).map_err(utf8_error)?;
        visitor.visit_borrowed_str(s)
    }

    #[inline]
    fn deserialize_string<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let s = borrow_utf8(self.require()?).map_err(utf8_error)?;
        visitor.visit_str(s)
    }

    fn deserialize_bytes<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_bytes(self.require()?)
    }

    fn deserialize_byte_buf<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_bytes(self.require()?)
    }

    #[inline]
    fn deserialize_option<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if self.present && !self.null {
            visitor.visit_some(self)
        } else {
            visitor.visit_none()
        }
    }

    fn deserialize_unit<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: de::Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: de::Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: de::Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Error> {
        Err(Error::detailed(
            ErrorKind::Serde,
            "sequences are not supported as values within a single CSV field; \
             use a top-level sequence for multiple fields",
        ))
    }

    fn deserialize_tuple<V: de::Visitor<'de>>(self, _len: usize, _visitor: V) -> Result<V::Value, Error> {
        Err(Error::detailed(
            ErrorKind::Serde,
            "tuples are not supported as values within a single CSV field",
        ))
    }

    fn deserialize_tuple_struct<V: de::Visitor<'de>>(self, _name: &'static str, _len: usize, _visitor: V) -> Result<V::Value, Error> {
        Err(Error::detailed(
            ErrorKind::Serde,
            "tuple structs are not supported as values within a single CSV field",
        ))
    }

    fn deserialize_map<V: de::Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Error> {
        Err(Error::detailed(
            ErrorKind::Serde,
            "maps are not supported as values within a single CSV field",
        ))
    }

    fn deserialize_struct<V: de::Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Error> {
        Err(Error::detailed(
            ErrorKind::Serde,
            "structs are not supported as values within a single CSV field",
        ))
    }

    fn deserialize_enum<V: de::Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_enum(UnitEnumAccess { bytes: self.require()? })
    }

    fn deserialize_identifier<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }
}

/// Visit `fields` as a sequence and reject any field the visitor left unread.
/// This matches the headered map path so a headerless record cannot silently
/// drop trailing columns.
fn visit_every_field<'de, F, V>(fields: F, visitor: V) -> Result<V::Value, Error>
where
    F: ExactSizeIterator<Item = (&'de [u8], bool)>,
    V: de::Visitor<'de>,
{
    let mut seq = SeqDeserializer::new(fields);
    let value = visitor.visit_seq(&mut seq)?;
    seq.end()?;
    Ok(value)
}

pub(super) struct SeqDeserializer<F> {
    fields: F,
    index: usize,
}

impl<F> SeqDeserializer<F> {
    pub(super) const fn new(fields: F) -> Self {
        Self { fields, index: 0 }
    }

    /// Fail with [`ErrorKind::FieldCountMismatch`] at the first unread field
    /// when the visitor stopped before the end of the record.
    #[inline]
    fn end(&self) -> Result<(), Error>
    where
        F: ExactSizeIterator,
    {
        let trailing = self.fields.len();
        if trailing == 0 {
            return Ok(());
        }
        Err(trailing_fields_error(self.index, trailing))
    }
}

impl<'de, F> de::SeqAccess<'de> for SeqDeserializer<F>
where
    F: ExactSizeIterator<Item = (&'de [u8], bool)>,
{
    type Error = Error;

    #[inline]
    fn next_element_seed<S>(&mut self, seed: S) -> Result<Option<S::Value>, Error>
    where
        S: de::DeserializeSeed<'de>,
    {
        match self.fields.next() {
            None => Ok(None),
            Some((bytes, null)) => {
                let index = self.index;
                self.index += 1;
                seed.deserialize(FieldDeserializer::present(bytes, null))
                    .map(Some)
                    .map_err(|error| annotate_seq_error(index, error))
            }
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.fields.len())
    }
}

/// Deserializes a header-backed row as a Serde map and enforces that the row
/// does not have more fields than the header, even if the visitor returns early
/// without draining every key.
#[inline]
fn visit_header_map<'de, F, N, V>(cache: &'de StructCache, fields: NullableFields<F, N>, visitor: V) -> Result<V::Value, Error>
where
    F: ExactSizeIterator<Item = &'de [u8]>,
    N: NullSource,
    V: de::Visitor<'de>,
{
    let original_len = fields.len();
    let value = visitor.visit_map(MapDeserializer::full(cache, fields))?;
    let columns = cache.column_count();
    if original_len > columns {
        return Err(trailing_fields_error(columns, original_len - columns));
    }
    Ok(value)
}

/// Serde `MapAccess` over a header-backed CSV row.
///
/// Row-width validation is independent of visitor iteration: header-backed
/// entry points call [`visit_header_map`] so rows wider than the header fail
/// with [`ErrorKind::FieldCountMismatch`] even when a visitor stops early.
struct MapDeserializer<'de, F> {
    cache: &'de StructCache,
    fields: F,
    /// Original CSV column index of the pair currently being yielded.
    column: usize,
    /// Whether `next_key_seed` yielded the key for the pending value.
    has_key: bool,
}

impl<'de, F> MapDeserializer<'de, F> {
    #[inline]
    const fn full(cache: &'de StructCache, fields: F) -> Self {
        Self {
            cache,
            fields,
            column: 0,
            has_key: false,
        }
    }

    /// Returns the next validated header name, or `Ok(None)` once all headers
    /// are consumed and no trailing fields remain.
    #[inline]
    fn next_column_name(&self) -> Result<Option<&'de str>, Error>
    where
        F: ExactSizeIterator<Item = (&'de [u8], bool)>,
    {
        match self.cache.column_name(self.column) {
            Ok(Some(name)) => Ok(Some(name)),
            Err((invalid_col, error)) => Err(invalid_header_utf8_error(invalid_col, error)),
            Ok(None) => {
                let trailing = self.fields.len();
                if trailing != 0 {
                    return Err(trailing_fields_error(self.cache.column_count(), trailing));
                }
                Ok(None)
            }
        }
    }
}

impl<'de, F> de::MapAccess<'de> for MapDeserializer<'de, F>
where
    F: ExactSizeIterator<Item = (&'de [u8], bool)>,
{
    type Error = Error;

    #[inline]
    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Error>
    where
        K: de::DeserializeSeed<'de>,
    {
        let Some(name) = self.next_column_name()? else {
            return Ok(None);
        };

        let key = seed
            .deserialize(de::value::BorrowedStrDeserializer::<Error>::new(name))
            .map_err(|error| annotate_map_error(self.cache, self.column, true, error))?;
        self.has_key = true;
        Ok(Some(key))
    }

    #[inline]
    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Error>
    where
        V: de::DeserializeSeed<'de>,
    {
        let has_key = mem::replace(
            &mut self.has_key,
            // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "The replacement does not change the returned pending-key flag; the next valid separate value is preceded by a key that overwrites it, and next_entry never reads it")]
            false,
        );
        let field = match self.fields.next() {
            Some((bytes, null)) => FieldDeserializer::present(bytes, null),
            None => FieldDeserializer::missing(),
        };
        let index = self.column;
        self.column += 1;
        seed.deserialize(field)
            .map_err(|error| annotate_map_error(self.cache, index, has_key, error))
    }

    #[inline]
    fn next_entry_seed<K, V>(&mut self, kseed: K, vseed: V) -> Result<Option<(K::Value, V::Value)>, Error>
    where
        K: de::DeserializeSeed<'de>,
        V: de::DeserializeSeed<'de>,
    {
        let Some(name) = self.next_column_name()? else {
            return Ok(None);
        };
        let index = self.column;
        let k = kseed
            .deserialize(de::value::BorrowedStrDeserializer::<Error>::new(name))
            .map_err(|error| annotate_map_error(self.cache, index, true, error))?;
        self.column = index + 1;
        let field = match self.fields.next() {
            Some((bytes, null)) => FieldDeserializer::present(bytes, null),
            None => FieldDeserializer::missing(),
        };
        let v = vseed
            .deserialize(field)
            .map_err(|error| annotate_map_error(self.cache, index, true, error))?;
        Ok(Some((k, v)))
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.cache.column_count() - self.column)
    }
}

/// Enum access that only supports unit variants (matched by name).
struct UnitEnumAccess<'de> {
    bytes: &'de [u8],
}

impl<'de> de::EnumAccess<'de> for UnitEnumAccess<'de> {
    type Error = Error;
    type Variant = UnitVariantAccess;

    fn variant_seed<V>(self, seed: V) -> Result<(V::Value, Self::Variant), Error>
    where
        V: de::DeserializeSeed<'de>,
    {
        let s = borrow_utf8(self.bytes).map_err(utf8_error)?;
        seed.deserialize(s.into_deserializer()).map(|val| (val, UnitVariantAccess))
    }
}

/// Variant access that only permits unit variants.
struct UnitVariantAccess;

impl<'de> de::VariantAccess<'de> for UnitVariantAccess {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        Ok(())
    }

    fn newtype_variant_seed<T>(self, _seed: T) -> Result<T::Value, Error>
    where
        T: de::DeserializeSeed<'de>,
    {
        Err(Error::detailed(
            ErrorKind::Serde,
            "newtype enum variants are not supported in CSV; only unit variants are allowed",
        ))
    }

    fn tuple_variant<V>(self, _len: usize, _visitor: V) -> Result<V::Value, Error>
    where
        V: de::Visitor<'de>,
    {
        Err(Error::detailed(
            ErrorKind::Serde,
            "tuple enum variants are not supported in CSV; only unit variants are allowed",
        ))
    }

    fn struct_variant<V>(self, _fields: &'static [&'static str], _visitor: V) -> Result<V::Value, Error>
    where
        V: de::Visitor<'de>,
    {
        Err(Error::detailed(
            ErrorKind::Serde,
            "struct enum variants are not supported in CSV; only unit variants are allowed",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use serde::Deserialize;
    use serde::de::{DeserializeSeed, MapAccess as _};

    use super::*;
    use crate::config::{FormatOptions, Headers, Nulls, ParseOptions};
    use crate::span::SpanSet;
    use crate::stream::adapters::SliceReader;

    #[derive(Debug)]
    struct AnyMap;

    impl<'de> de::Visitor<'de> for AnyMap {
        type Value = Self;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a map")
        }
        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
            while map.next_entry::<de::IgnoredAny, de::IgnoredAny>()?.is_some() {}
            Ok(self)
        }
    }

    impl<'de> de::Deserialize<'de> for AnyMap {
        fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(Self)
        }
    }

    #[test]
    fn any_map_deserialization_rejects_repeated_headers_even_in_short_rows() {
        let headers: ByteRecord = ["same", "same"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        let deserializer = CsvDeserializer::new([b"value".as_slice()].into_iter(), Some(&cache));
        let error = de::Deserializer::deserialize_any(deserializer, AnyMap).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
        assert_eq!(error.location().field, 1);
        assert_eq!(error.field_name(), Some("same"));
    }

    #[test]
    fn scalar_errors_preserve_the_exact_expected_value_diagnostics() {
        let boolean = bool::deserialize(FieldDeserializer::present(b"maybe", false)).expect_err("not a boolean");
        assert_eq!(boolean.kind(), ErrorKind::Serde);
        assert_eq!(boolean.to_string(), "expected \"true\", \"false\", \"1\", or \"0\"");
        let character = char::deserialize(FieldDeserializer::present(b"ab", false)).expect_err("two characters");
        assert_eq!(character.kind(), ErrorKind::Serde);
        assert_eq!(character.to_string(), "expected a single character, got more than one");
    }

    #[test]
    fn scalar_records_reject_a_second_field_and_keep_present_empty_values() {
        for fields in [vec![b"value".as_slice()], vec![b"".as_slice()]] {
            let decoded = String::deserialize(CsvDeserializer::new(fields.iter().copied(), None)).expect("one field");
            assert_eq!(decoded.as_bytes(), fields[0]);
        }
        let error = String::deserialize(CsvDeserializer::new([b"first".as_slice(), b"second"].into_iter(), None))
            .expect_err("a scalar cannot silently discard the second field");
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 1, actual: 2 });
        assert_eq!(error.location().field, 1);
    }

    #[test]
    fn map_entry_deserialization_distinguishes_empty_values_and_nulls_and_propagates_bad_keys() {
        let headers: ByteRecord = ["empty", "null"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        let fields = [(b"".as_slice(), false), (b"".as_slice(), true)];
        let mut map = MapDeserializer::full(&cache, fields.into_iter());
        assert_eq!(
            map.next_entry::<String, Option<String>>().unwrap(),
            Some(("empty".into(), Some(String::new())))
        );
        assert_eq!(map.next_entry::<String, Option<String>>().unwrap(), Some(("null".into(), None)));
        assert_eq!(map.next_entry::<String, Option<String>>().unwrap(), None);
        let mut map = MapDeserializer::full(&cache, fields.into_iter());
        assert_eq!(map.next_entry::<u32, String>().unwrap_err().kind(), ErrorKind::Serde);

        let headers: ByteRecord = [b"ok".as_slice(), b"\xff"].into_iter().collect();
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        let mut map = MapDeserializer::full(&cache, fields.into_iter());
        assert_eq!(
            map.next_entry::<String, Option<String>>().unwrap(),
            Some(("ok".into(), Some(String::new())))
        );
        let error = map.next_entry::<String, Option<String>>().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Serde);
        assert_eq!(error.location().field, 1);
        assert!(error.to_string().starts_with("CSV header column 1 is not valid UTF-8:"));
        assert!(
            std::error::Error::source(&error)
                .expect("invalid header UTF-8 preserves source")
                .is::<str::Utf8Error>()
        );
    }

    #[test]
    fn no_nulls_skips_never_mark_a_field_null() {
        let mut flags = NoNulls;
        for skip in [0, 1, 63, 64, usize::MAX] {
            assert!(!flags.nth_null(skip));
            assert!(!flags.next_null());
            assert!(!flags.peek_null());
        }
    }

    #[test]
    fn skipping_nullable_fields_keeps_null_flags_aligned_with_both_storage_forms() {
        fn check<'a>(mut fields: impl Iterator<Item = (&'a [u8], bool)>) {
            assert_eq!(fields.nth(1), Some((b"".as_slice(), true)));
            assert_eq!(fields.next(), Some((b"".as_slice(), false)));
            assert_eq!(fields.nth(1), Some((b"kept".as_slice(), false)));
            assert_eq!(fields.next(), None);
        }

        let mut parser = SliceReader::with_options(
            b"skip\t\\N\t\t\\N\tkept\n",
            FormatOptions::MYSQL,
            ParseOptions::new().headers(Headers::None),
        )
        .expect("NULL-aware parser");
        let mut line = parser.next_line().expect("parse").expect("record");
        let record = line.record().expect("fields");
        let owned = ByteRecord::copied_from(&record);
        check(NullableFields {
            fields: record.iter(),
            nulls: FieldNulls::Spans(record.null_flags()),
        });
        check(NullableFields {
            fields: owned.iter(),
            nulls: FieldNulls::Endpoints(owned.null_flags()),
        });
    }

    #[derive(Debug, PartialEq)]
    enum Visited {
        Unit,
        None,
        Some(Box<Self>),
        Char(char),
        Bool(bool),
        Str(String),
        BorrowedStr(String),
        String(String),
        Bytes(Vec<u8>),
        BorrowedBytes(Vec<u8>),
        ByteBuf(Vec<u8>),
        Seq(Vec<String>),
        Newtype(Box<Self>),
        Enum(String),
    }

    struct ValueVisitor;
    impl<'de> de::Visitor<'de> for ValueVisitor {
        type Value = Visited;
        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a CSV value")
        }
        fn visit_unit<E>(self) -> Result<Visited, E> {
            Ok(Visited::Unit)
        }
        fn visit_none<E>(self) -> Result<Visited, E> {
            Ok(Visited::None)
        }
        fn visit_some<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Visited, D::Error> {
            deserializer.deserialize_any(self).map(|value| Visited::Some(Box::new(value)))
        }
        fn visit_char<E>(self, v: char) -> Result<Visited, E> {
            Ok(Visited::Char(v))
        }
        fn visit_bool<E>(self, v: bool) -> Result<Visited, E> {
            Ok(Visited::Bool(v))
        }
        fn visit_str<E>(self, v: &str) -> Result<Visited, E> {
            Ok(Visited::Str(v.to_owned()))
        }
        fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Visited, E> {
            Ok(Visited::BorrowedStr(v.to_owned()))
        }
        fn visit_string<E>(self, v: String) -> Result<Visited, E> {
            Ok(Visited::String(v))
        }
        fn visit_bytes<E>(self, v: &[u8]) -> Result<Visited, E> {
            Ok(Visited::Bytes(v.to_vec()))
        }
        fn visit_borrowed_bytes<E>(self, v: &'de [u8]) -> Result<Visited, E> {
            Ok(Visited::BorrowedBytes(v.to_vec()))
        }
        fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Visited, E> {
            Ok(Visited::ByteBuf(v))
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Visited, A::Error> {
            let mut fields = Vec::new();
            while let Some(field) = seq.next_element::<String>()? {
                fields.push(field);
            }
            Ok(Visited::Seq(fields))
        }
        fn visit_newtype_struct<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Visited, D::Error> {
            deserializer.deserialize_any(self).map(|value| Visited::Newtype(Box::new(value)))
        }
        fn visit_enum<A: de::EnumAccess<'de>>(self, data: A) -> Result<Visited, A::Error> {
            let (variant, access) = data.variant::<String>()?;
            de::VariantAccess::unit_variant(access)?;
            Ok(Visited::Enum(variant))
        }
    }

    struct DummySeed;
    impl<'de> DeserializeSeed<'de> for DummySeed {
        type Value = ();
        fn deserialize<D: de::Deserializer<'de>>(self, _deserializer: D) -> Result<Self::Value, D::Error> {
            Ok(())
        }
    }

    #[test]
    fn field_visitor_receives_exact_scalars_and_option_payload() {
        assert_eq!(
            de::Deserializer::deserialize_char(FieldDeserializer::present(b"x", false), ValueVisitor).unwrap(),
            Visited::Char('x')
        );
        for (bytes, expected) in [(b"true".as_slice(), true), (b"0".as_slice(), false)] {
            assert_eq!(
                de::Deserializer::deserialize_bool(FieldDeserializer::present(bytes, false), ValueVisitor).unwrap(),
                Visited::Bool(expected)
            );
        }
        assert_eq!(
            de::Deserializer::deserialize_option(FieldDeserializer::present(b"value", false), ValueVisitor).unwrap(),
            Visited::Some(Box::new(Visited::BorrowedStr("value".to_owned())))
        );
        assert_eq!(
            de::Deserializer::deserialize_enum(FieldDeserializer::present(b"Red", false), "Color", &["Red"], ValueVisitor).unwrap(),
            Visited::Enum("Red".to_owned())
        );
    }

    #[test]
    fn test_field_deserializer_unsupported_methods() {
        let fd = FieldDeserializer::present(b"test", false);
        assert_eq!(
            de::Deserializer::deserialize_seq(fd, ValueVisitor).unwrap_err().kind(),
            ErrorKind::Serde
        );

        let fd = FieldDeserializer::present(b"test", false);
        assert_eq!(
            de::Deserializer::deserialize_tuple(fd, 2, ValueVisitor).unwrap_err().kind(),
            ErrorKind::Serde
        );

        let fd = FieldDeserializer::present(b"test", false);
        assert_eq!(
            de::Deserializer::deserialize_tuple_struct(fd, "T", 2, ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );

        let fd = FieldDeserializer::present(b"test", false);
        assert_eq!(
            de::Deserializer::deserialize_map(fd, ValueVisitor).unwrap_err().kind(),
            ErrorKind::Serde
        );

        let fd = FieldDeserializer::present(b"test", false);
        assert_eq!(
            de::Deserializer::deserialize_struct(fd, "S", &[], ValueVisitor).unwrap_err().kind(),
            ErrorKind::Serde
        );

        let uva = UnitVariantAccess;
        assert_eq!(
            de::VariantAccess::newtype_variant_seed(uva, DummySeed).unwrap_err().kind(),
            ErrorKind::Serde
        );

        let uva = UnitVariantAccess;
        assert_eq!(
            de::VariantAccess::tuple_variant(uva, 2, ValueVisitor).unwrap_err().kind(),
            ErrorKind::Serde
        );

        let uva = UnitVariantAccess;
        assert_eq!(
            de::VariantAccess::struct_variant(uva, &[], ValueVisitor).unwrap_err().kind(),
            ErrorKind::Serde
        );
    }

    #[test]
    fn csv_deserializer_handles_units_newtypes_tuples_enums_and_empty_options() {
        #[derive(serde::Deserialize, PartialEq, Debug)]
        enum Color {
            Red,
            Green,
        }

        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct UnheadedStruct {
            a: String,
            b: i32,
        }

        let pair: &[&[u8]] = &[b"a", b"b"];
        let de = CsvDeserializer::new_null_aware(pair.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(
            <HashMap<String, String> as Deserialize>::deserialize(de).unwrap_err().kind(),
            ErrorKind::Serde
        );

        let single: &[&[u8]] = &[b"Red"];
        let de = CsvDeserializer::new_null_aware(single.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(<Color as Deserialize>::deserialize(de).unwrap(), Color::Red);

        let de1 = CsvDeserializer::new_null_aware(single.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(de::Deserializer::deserialize_unit(de1, ValueVisitor).unwrap(), Visited::Unit);

        let de2 = CsvDeserializer::new_null_aware(single.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(
            de::Deserializer::deserialize_unit_struct(de2, "Unit", ValueVisitor).unwrap(),
            Visited::Unit
        );

        let fields_str: &[&[u8]] = &[b"hello"];
        let de3 = CsvDeserializer::new_null_aware(fields_str.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(
            de::Deserializer::deserialize_newtype_struct(de3, "NewType", ValueVisitor).unwrap(),
            Visited::Newtype(Box::new(Visited::Seq(vec!["hello".to_owned()])))
        );

        let fields_ts: &[&[u8]] = &[b"hello", b"42"];
        let de4 = CsvDeserializer::new_null_aware(fields_ts.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(
            de::Deserializer::deserialize_tuple(de4, 2, ValueVisitor).unwrap(),
            Visited::Seq(vec!["hello".to_owned(), "42".to_owned()])
        );

        let de4_ts = CsvDeserializer::new_null_aware(fields_ts.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(
            de::Deserializer::deserialize_tuple_struct(de4_ts, "TupleStruct", 2, ValueVisitor).unwrap(),
            Visited::Seq(vec!["hello".to_owned(), "42".to_owned()])
        );

        let de5 = CsvDeserializer::new_null_aware(single.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(de::Deserializer::deserialize_ignored_any(de5, ValueVisitor).unwrap(), Visited::Unit);

        let empty_fields: &[&[u8]] = &[];
        let de_empty = CsvDeserializer::new_null_aware(empty_fields.iter().copied(), FieldNulls::Disabled, None);
        assert_eq!(<Option<String> as Deserialize>::deserialize(de_empty).unwrap(), None);

        let de_struct_no_hdr = CsvDeserializer::new_null_aware(fields_ts.iter().copied(), FieldNulls::Disabled, None);
        let unheaded: UnheadedStruct = Deserialize::deserialize(de_struct_no_hdr).unwrap();
        assert_eq!(unheaded.a, "hello");
        assert_eq!(unheaded.b, 42);
    }

    #[test]
    fn field_deserializer_handles_scalars_wrappers_and_invalid_utf8_any() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        enum TestEnum {
            Foo,
            Bar,
        }

        assert_eq!(
            de::Deserializer::deserialize_char(FieldDeserializer::present(b"", false), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_char(FieldDeserializer::present(b"ab", false), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_bool(FieldDeserializer::present(b"maybe", false), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_byte_buf(FieldDeserializer::present(b"abc", false), ValueVisitor).unwrap(),
            Visited::Bytes(b"abc".to_vec())
        );
        assert_eq!(
            de::Deserializer::deserialize_unit(FieldDeserializer::present(b"", false), ValueVisitor).unwrap(),
            Visited::Unit
        );
        assert_eq!(
            de::Deserializer::deserialize_unit_struct(FieldDeserializer::present(b"", false), "U", ValueVisitor).unwrap(),
            Visited::Unit
        );
        assert_eq!(
            de::Deserializer::deserialize_newtype_struct(FieldDeserializer::present(b"nt", false), "NewType", ValueVisitor).unwrap(),
            Visited::Newtype(Box::new(Visited::BorrowedStr("nt".to_owned())))
        );
        assert_eq!(
            de::Deserializer::deserialize_bytes(FieldDeserializer::present(b"abc", false), ValueVisitor).unwrap(),
            Visited::BorrowedBytes(b"abc".to_vec())
        );
        assert_eq!(
            de::Deserializer::deserialize_str(FieldDeserializer::present(b"abc", false), ValueVisitor).unwrap(),
            Visited::BorrowedStr("abc".to_owned())
        );
        assert_eq!(
            de::Deserializer::deserialize_string(FieldDeserializer::present(b"abc", false), ValueVisitor).unwrap(),
            Visited::Str("abc".to_owned())
        );
        assert_eq!(
            de::Deserializer::deserialize_any(FieldDeserializer::present(b"\xff\xfe", false), ValueVisitor).unwrap(),
            Visited::BorrowedBytes(b"\xff\xfe".to_vec())
        );
        assert_eq!(
            <i32 as Deserialize>::deserialize(FieldDeserializer::present(b"not_an_int", false))
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert!(
            <f64 as Deserialize>::deserialize(FieldDeserializer::present(b"NaN", false))
                .unwrap()
                .is_nan()
        );
        assert_eq!(
            <TestEnum as Deserialize>::deserialize(FieldDeserializer::present(b"Foo", false)).unwrap(),
            TestEnum::Foo
        );
        assert_eq!(
            <Option<String> as Deserialize>::deserialize(FieldDeserializer::present(b"val", false)).unwrap(),
            Some("val".to_owned())
        );
    }

    #[test]
    fn field_deserializer_missing_rejects_required_types_and_yields_none_for_option() {
        assert_eq!(
            de::Deserializer::deserialize_bool(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_i8(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_f32(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_char(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_str(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_string(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_bytes(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_byte_buf(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_enum(FieldDeserializer::missing(), "E", &[], ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_any(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_identifier(FieldDeserializer::missing(), ValueVisitor)
                .unwrap_err()
                .kind(),
            ErrorKind::Serde
        );
        assert_eq!(
            de::Deserializer::deserialize_option(FieldDeserializer::missing(), ValueVisitor).unwrap(),
            Visited::None
        );
    }

    #[test]
    fn field_nulls_endpoints_and_spans_track_peek_and_next() {
        let mut br = ByteRecord::new();
        br.push_field(b"a");
        br.push_null();
        let mut fn_ep = FieldNulls::Endpoints(br.null_flags());
        assert!(!fn_ep.peek());
        assert!(!fn_ep.next());
        assert!(fn_ep.peek());
        assert!(fn_ep.next());
        assert!(!fn_ep.next());

        let mut parser = SliceReader::with_options(
            b"a,\\N\n",
            FormatOptions::CSV.nulls(Nulls::Mysql),
            ParseOptions::new().headers(Headers::None),
        )
        .unwrap();
        let mut line = parser.next_line().unwrap().unwrap();
        let rec = line.record().unwrap();
        let mut field_nulls_spans = FieldNulls::Spans(rec.null_flags());
        assert!(!field_nulls_spans.peek());
        assert!(!field_nulls_spans.next());
        assert!(field_nulls_spans.peek());
        assert!(field_nulls_spans.next());
        assert!(!field_nulls_spans.next());
    }

    #[test]
    fn map_deserializer_skips_unmapped_leading_columns() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct PartialStruct {
            col2: String,
        }

        let mut cache = StructCache::new();
        let mut headers = ByteRecord::new();
        headers.append_field(b"col1");
        headers.append_field(b"col2");
        cache.sync(Some(&headers));
        let field_slice: &[&[u8]] = &[b"val1", b"val2"];
        let de_map = CsvDeserializer::new_null_aware(field_slice.iter().copied(), FieldNulls::Disabled, Some(&cache));
        let ps: PartialStruct = Deserialize::deserialize(de_map).unwrap();
        assert_eq!(ps.col2, "val2");
    }

    #[test]
    fn exhausted_null_flag_iterators_stay_false() {
        let record = ByteRecord::new();
        let mut endpoints = FieldNulls::Endpoints(record.null_flags());
        assert!(!endpoints.next());
        assert!(!endpoints.next());

        let spans = SpanSet::new();
        let scratch = Vec::new();
        let record = Record::new(spans.resolved(b"", &scratch), 0..0, 0).with_null_aware(true);
        let mut spans = FieldNulls::Spans(record.null_flags());
        assert!(!spans.next());
        assert!(!spans.next());
    }

    #[test]
    fn deserialization_shape_errors_keep_their_diagnostics() {
        let fields: &[&[u8]] = &[b"value"];
        let deserializer = CsvDeserializer::new_null_aware(fields.iter().copied(), FieldNulls::Disabled, None);
        let error = <BTreeMap<String, String> as Deserialize>::deserialize(deserializer).expect_err("maps need headers");
        assert!(error.to_string().contains(
            "cannot deserialize a map from a CSV record without headers; set ParseOptions::headers and deserialize through the parser, for example with Line::deserialized"
        ));

        let error = FieldDeserializer::missing()
            .require()
            .expect_err("a missing required field must fail");
        assert!(error.to_string().contains("required CSV field is absent"));

        let error = de::Deserializer::deserialize_char(FieldDeserializer::present(b"", false), ValueVisitor)
            .expect_err("an empty character must fail");
        assert!(error.to_string().contains("expected a single character, got an empty field"));

        let error = de::Deserializer::deserialize_seq(FieldDeserializer::present(b"value", false), ValueVisitor)
            .expect_err("a sequence cannot occupy one field");
        assert!(
            error
                .to_string()
                .contains("sequences are not supported as values within a single CSV field; use a top-level sequence for multiple fields")
        );

        let error = de::Deserializer::deserialize_tuple_struct(FieldDeserializer::present(b"value", false), "Pair", 2, ValueVisitor)
            .expect_err("a tuple struct cannot occupy one field");
        assert!(
            error
                .to_string()
                .contains("tuple structs are not supported as values within a single CSV field")
        );

        let error = de::Deserializer::deserialize_map(FieldDeserializer::present(b"value", false), ValueVisitor)
            .expect_err("a map cannot occupy one field");
        assert!(
            error
                .to_string()
                .contains("maps are not supported as values within a single CSV field")
        );

        let error = de::Deserializer::deserialize_struct(FieldDeserializer::present(b"value", false), "Nested", &[], ValueVisitor)
            .expect_err("a struct cannot occupy one field");
        assert!(
            error
                .to_string()
                .contains("structs are not supported as values within a single CSV field")
        );
    }

    #[test]
    fn sequence_errors_report_the_exact_field_index() {
        let fields: &[&[u8]] = &[b"1", b"not-a-number"];
        let deserializer = CsvDeserializer::new_null_aware(fields.iter().copied(), FieldNulls::Disabled, None);
        let error = <(u32, u32) as Deserialize>::deserialize(deserializer).expect_err("the second field is invalid");
        assert_eq!(error.location().field, 1);
    }

    #[test]
    fn invalid_header_errors_begin_at_the_invalid_column() {
        let mut headers = ByteRecord::new();
        headers.push_field("valid");
        headers.push_field(b"\xff");
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        let fields: &[&[u8]] = &[b"first", b"second"];
        let nullable = fields.iter().copied().map(|field| (field, false));
        let mut map = MapDeserializer::full(&cache, nullable);

        assert_eq!(map.next_key::<String>().expect("valid key").as_deref(), Some("valid"));
        assert_eq!(map.next_value::<String>().expect("valid value"), "first");
        let error = map.next_key::<String>().expect_err("the second header is invalid");
        assert_eq!(error.location().field, 1);
        assert!(error.to_string().contains("CSV header column 1 is not valid UTF-8"));
        assert!(
            std::error::Error::source(&error)
                .expect("invalid header UTF-8 preserves source")
                .is::<str::Utf8Error>()
        );
    }

    #[test]
    fn map_value_errors_keep_the_header_name_and_column_index() {
        #[derive(Debug, serde::Deserialize)]
        #[expect(dead_code, reason = "deserialization fails on the second field")]
        struct Numbers {
            first: u32,
            second: u32,
        }

        let mut headers = ByteRecord::new();
        headers.push_field("first");
        headers.push_field("second");
        let fields: &[&[u8]] = &[b"1", b"bad"];
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        let deserializer = CsvDeserializer::new_null_aware(fields.iter().copied(), FieldNulls::Disabled, Some(&cache));
        let error = Numbers::deserialize(deserializer).expect_err("second is not a number");
        assert_eq!(error.location().field, 1);
        assert_eq!(error.field_name(), Some("second"));
    }

    #[test]
    fn map_size_hint_tracks_remaining_header_columns() {
        let mut headers = ByteRecord::new();
        headers.push_field("a");
        headers.push_field("b");
        headers.push_field("c");
        let fields: &[&[u8]] = &[b"1", b"2", b"3"];
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));
        let nullable = fields.iter().copied().map(|field| (field, false));
        let mut map = MapDeserializer::full(&cache, nullable);

        assert_eq!(map.size_hint(), Some(3));
        assert_eq!(map.next_key::<String>().unwrap().as_deref(), Some("a"));
        assert_eq!(map.next_value::<String>().unwrap(), "1");
        assert_eq!(map.size_hint(), Some(2));
        assert_eq!(map.next_key::<String>().unwrap().as_deref(), Some("b"));
        assert_eq!(map.next_value::<String>().unwrap(), "2");
        assert_eq!(map.size_hint(), Some(1));
        assert_eq!(map.next_key::<String>().unwrap().as_deref(), Some("c"));
        assert_eq!(map.next_value::<String>().unwrap(), "3");
        assert_eq!(map.size_hint(), Some(0));
    }

    #[test]
    fn header_backed_early_returning_visitor_still_rejects_wider_rows() {
        struct EarlyStopVisitor;

        impl<'de> de::Visitor<'de> for EarlyStopVisitor {
            type Value = String;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map stopping after the first entry")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let _key = map.next_key::<String>()?.expect("first key");
                let value = map.next_value::<String>()?;
                Ok(value)
            }
        }

        let mut headers = ByteRecord::new();
        headers.push_field("a");
        headers.push_field("b");
        let fields: &[&[u8]] = &[b"1", b"2", b"extra"];
        let mut cache = StructCache::new();
        cache.sync(Some(&headers));

        for entry in [0, 1, 2] {
            let de = CsvDeserializer::new(fields.iter().copied(), Some(&cache));
            let error = match entry {
                0 => de::Deserializer::deserialize_any(de, EarlyStopVisitor).unwrap_err(),
                1 => de::Deserializer::deserialize_map(de, EarlyStopVisitor).unwrap_err(),
                _ => de::Deserializer::deserialize_struct(de, "Row", &["a", "b"], EarlyStopVisitor).unwrap_err(),
            };
            assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 3 });
        }
    }

    #[test]
    fn numeric_serde_parse_error_preserves_source_without_leaking_raw_bytes() {
        use std::error::Error as StdError;

        let fields: &[&[u8]] = &[b"secret_bad_42"];
        let de = CsvDeserializer::new(fields.iter().copied(), None);
        let error = u32::deserialize(de).expect_err("invalid u32");
        assert_eq!(error.kind(), ErrorKind::Serde);
        let rendered = error.to_string();
        assert!(rendered.contains("u32"), "unexpected display message: {rendered}");
        assert!(!rendered.contains("secret_bad_42"), "raw bytes leaked: {rendered}");
        let debug = format!("{error:?}");
        assert!(debug.contains("DetailedCause"), "unexpected debug output: {debug}");
        assert!(!debug.contains("secret_bad_42"), "raw bytes leaked in debug: {debug}");
        assert!(error.clone().into_io_error().is_none());
        let source = error.source().expect("numeric parse failure preserves source");
        assert!(source.is::<core::num::ParseIntError>());
        let source_msg = source.to_string();
        assert!(!source_msg.contains("secret_bad_42"), "raw bytes leaked: {source_msg}");
    }
}
