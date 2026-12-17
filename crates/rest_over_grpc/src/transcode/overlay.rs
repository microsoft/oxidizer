// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Deserializes a JSON body with typed query-field overlays.
//!
//! Body values remain borrowed [`RawValue`](serde_json::value::RawValue)s.
//! Query values adapt to the scalar, sequence, or nested message type requested
//! by serde.

use core::fmt;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::vec::IntoIter;

use serde::de::value::{StrDeserializer, StringDeserializer};
use serde::de::{DeserializeOwned, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Deserializer as JsonDeserializer, Error as JsonError, Number, Value, from_slice, from_str};
use smallvec::{SmallVec, smallvec};

use super::request_body_kind::RequestBodyKind;
use super::{TranscodeError, percent};

#[derive(Debug)]
struct QueryScalar<'a> {
    text: Cow<'a, str>,
    enum_number: Option<i32>,
}

#[derive(Clone, Copy)]
pub(super) struct QueryLookup {
    pub(super) json_name: fn(usize, &str) -> &str,
    pub(super) child: fn(usize, &str) -> Option<(usize, bool)>,
    pub(super) enum_number: fn(usize, &str, &str) -> Option<i32>,
}

#[derive(Clone, Copy)]
enum FieldKeys {
    Manual,
    Message { id: usize, lookup: QueryLookup },
    Map { id: usize, lookup: QueryLookup },
    Unresolved,
}

impl FieldKeys {
    fn root(lookup: Option<QueryLookup>) -> Self {
        match lookup {
            Some(lookup) => Self::Message { id: 0, lookup },
            None => Self::Manual,
        }
    }

    fn child(self, key: &str) -> Self {
        match self {
            Self::Manual | Self::Unresolved => self,
            Self::Message { id, lookup } | Self::Map { id, lookup } => match (lookup.child)(id, key) {
                Some((id, true)) => Self::Map { id, lookup },
                Some((id, false)) => Self::Message { id, lookup },
                None => Self::Unresolved,
            },
        }
    }

    fn scalar<'a>(self, key: &str, text: Cow<'a, str>) -> QueryScalar<'a> {
        let enum_number = match self {
            Self::Message { id, lookup } | Self::Map { id, lookup } => (lookup.enum_number)(id, key, &text),
            Self::Manual | Self::Unresolved => None,
        };
        QueryScalar { text, enum_number }
    }

    fn query_key(self, key: &str) -> &str {
        match self {
            Self::Message { id, lookup } => (lookup.json_name)(id, key),
            _ => key,
        }
    }

    fn body_key(self, key: &str) -> Cow<'_, str> {
        self.override_key(self.query_key(key))
    }

    // Generated query keys already use JSON names. Manual requests only
    // normalize names for matching, not for deserialization.
    fn override_key(self, key: &str) -> Cow<'_, str> {
        if matches!(self, Self::Manual) {
            normalized_key(key)
        } else {
            Cow::Borrowed(key)
        }
    }

    // Split before decoding: an escaped dot is data in a map key but separates
    // message fields. A literal dot always starts the next segment.
    fn split_query_path(self, path: &str) -> (&str, Option<&str>) {
        // #[gamma::skip(collection.reverse_array, reason = "match_indices searches for either character in input order, independent of pattern order")]
        for (index, marker) in path.match_indices(['.', '%']) {
            let rest = &path[index + 1..];
            if marker == "." {
                return (&path[..index], Some(rest));
            }
            if !matches!(self, Self::Map { .. })
                && let Some(tail) = rest.strip_prefix("2E").or_else(|| rest.strip_prefix("2e"))
            {
                return (&path[..index], Some(tail));
            }
        }
        (path, None)
    }
}

fn query_text(raw: &str) -> Result<Cow<'_, str>, TranscodeError> {
    percent::decode_query(raw).ok_or_else(|| TranscodeError::invalid_encoding("query parameter value"))
}

/// Decodes through the overlay when the direct field-body path does not apply.
pub(super) fn try_decode_overlay<T: DeserializeOwned>(
    body_kind: &RequestBodyKind,
    query: &[(&str, &str)],
    body: &[u8],
    lookup: Option<QueryLookup>,
) -> Option<Result<T, TranscodeError>> {
    let whole_body = match body_kind {
        RequestBodyKind::None => None,
        RequestBodyKind::Whole => Some(body),
        RequestBodyKind::Field(field) => {
            if query.is_empty() {
                return None;
            }
            let entries = if body.is_empty() {
                Vec::new()
            } else {
                let raw = match from_slice::<&RawValue>(body) {
                    Ok(raw) => raw,
                    Err(error) => return Some(Err(TranscodeError::body(error))),
                };
                vec![(field.to_string(), raw)]
            };
            return Some(decode_tree_entries(entries, query, lookup));
        }
    };

    if all_flat(query) && !query.iter().any(|(key, _)| percent::needs_decoding(key, true)) {
        Some(decode_flat(whole_body, query, lookup))
    } else {
        Some(decode_tree(whole_body, query, lookup))
    }
}

fn all_flat(query: &[(&str, &str)]) -> bool {
    query.iter().all(|(key, _)| !key.contains('.'))
}

/// Manual registrations lack descriptors, so match body overrides using
/// the default proto3 `snake_case` to `lowerCamelCase` conversion.
fn normalized_key(key: &str) -> Cow<'_, str> {
    if !key.contains('_') {
        return Cow::Borrowed(key);
    }
    let mut normalized = String::with_capacity(key.len());
    let mut uppercase_next = false;
    for ch in key.chars() {
        if ch == '_' {
            uppercase_next = true;
        } else if uppercase_next {
            normalized.push(ch.to_ascii_uppercase());
            // #[gamma::skip(assign_value.default, reason = "bool::default is exactly the assigned false state")]
            uppercase_next = false;
        } else {
            normalized.push(ch);
        }
    }
    Cow::Owned(normalized)
}

type QueryValues<'de> = SmallVec<[QueryScalar<'de>; 2]>;
type FlatOverlay<'de> = SmallVec<[(&'de str, QueryValues<'de>); 8]>;
type FlatOverlayIndex<'de> = HashMap<&'de str, usize>;
type GroupedFlatQuery<'de> = (FlatOverlay<'de>, Option<FlatOverlayIndex<'de>>);

fn decode_flat<T: DeserializeOwned>(body: Option<&[u8]>, query: &[(&str, &str)], lookup: Option<QueryLookup>) -> Result<T, TranscodeError> {
    let (overlay, _) = group_flat_query(query, lookup)?;

    let body_entries = match body {
        Some(bytes) if !bytes.is_empty() => {
            let keys = FieldKeys::root(lookup);
            let overrides = overlay.iter().map(|(key, _)| keys.override_key(key)).collect();
            parse_body(bytes, keys, Some(&overrides))?.entries
        }
        _ => Vec::new(),
    };

    let map = OverlayMap {
        body: body_entries.into_iter(),
        overlay: overlay.into_iter(),
        pending: None,
    };
    T::deserialize(OverlayDeserializer { map }).map_err(TranscodeError::deserialize)
}

fn group_flat_query<'de>(query: &[(&'de str, &'de str)], lookup: Option<QueryLookup>) -> Result<GroupedFlatQuery<'de>, TranscodeError> {
    let mut overlay = FlatOverlay::new();
    let mut overlay_index: Option<FlatOverlayIndex<'de>> = None;
    let keys = FieldKeys::root(lookup);
    for (key, value) in query {
        let decoded = keys.scalar(key, query_text(value)?);
        let identity = keys.query_key(key);
        let existing = match &overlay_index {
            Some(index) => index.get(identity).copied(),
            None => overlay.iter().position(|(existing, _)| *existing == identity),
        };
        if let Some(index) = existing {
            overlay[index].1.push(decoded);
        } else {
            // #[gamma::skip(logical.and_remove_left, reason = "The overlay only grows: its inline-size equality occurs once, when the optional index has not yet been created")]
            if overlay_index.is_none() && overlay.len() == overlay.inline_size() {
                let mut index = HashMap::with_capacity(query.len());
                index.extend(overlay.iter().enumerate().map(|(position, (existing, _))| (*existing, position)));
                overlay_index = Some(index);
            }
            if let Some(index) = &mut overlay_index {
                index.insert(identity, overlay.len());
            }
            overlay.push((identity, smallvec![decoded]));
        }
    }
    Ok((overlay, overlay_index))
}

fn classify_body_error(bytes: &[u8], error: JsonError) -> TranscodeError {
    match from_slice::<Value>(bytes) {
        Err(source) => TranscodeError::body(source),
        // A valid JSON object that `BodyTop` rejects can only fail its duplicate-field check.
        Ok(Value::Object(_)) => TranscodeError::structure_source(error),
        Ok(_) => TranscodeError::structure("request body must be a JSON object"),
    }
}

struct DuplicateBodyField<'a> {
    field: &'a str,
    first: &'a str,
    submitted: &'a str,
}

impl fmt::Display for DuplicateBodyField<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "request body contains a duplicate field {:?}: first supplied as {:?}, repeated as {:?}",
            self.field, self.first, self.submitted
        )
    }
}

/// Borrowed values from the body's top-level object.
struct BodyTop<'de> {
    entries: Vec<(String, &'de RawValue)>,
}

struct BodyTopSeed<'a, 'q> {
    overrides: Option<&'a HashSet<Cow<'q, str>>>,
    keys: FieldKeys,
}

fn parse_body<'de>(bytes: &'de [u8], keys: FieldKeys, overrides: Option<&HashSet<Cow<'_, str>>>) -> Result<BodyTop<'de>, TranscodeError> {
    let mut deserializer = JsonDeserializer::from_slice(bytes);
    let body = BodyTopSeed { overrides, keys }
        .deserialize(&mut deserializer)
        .map_err(|error| classify_body_error(bytes, error))?;
    deserializer.end().map_err(TranscodeError::body)?;
    Ok(body)
}

impl<'de> DeserializeSeed<'de> for BodyTopSeed<'_, '_> {
    type Value = BodyTop<'de>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for BodyTopSeed<'_, '_> {
    type Value = BodyTop<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        let mut seen = HashMap::new();
        while let Some(key) = map.next_key::<String>()? {
            let normalized = self.keys.body_key(&key);
            let overridden = self.overrides.is_some_and(|overrides| overrides.contains(normalized.as_ref()));
            // The generated lookup maps proto names to JSON names, not back.
            // Retain a distinct first spelling even when the query overrides it.
            match seen.entry(normalized.into_owned()) {
                Entry::Vacant(entry) => {
                    let first = (entry.key() != &key).then(|| key.clone());
                    entry.insert(first);
                }
                Entry::Occupied(entry) => {
                    // For a proto/JSON pair, the spelling distinct from the
                    // JSON identity is the proto name, in either order.
                    let first = entry.get().as_deref();
                    return Err(serde::de::Error::custom(DuplicateBodyField {
                        field: first.unwrap_or(&key),
                        first: first.unwrap_or(entry.key()),
                        submitted: &key,
                    }));
                }
            }
            let value: &'de RawValue = map.next_value()?;
            if !overridden {
                entries.push((key, value));
            }
        }
        Ok(BodyTop { entries })
    }
}

enum Pending<'de> {
    Raw(&'de RawValue),
    Query(QueryValues<'de>),
}

struct OverlayMap<'de, B, O>
where
    B: Iterator<Item = (String, &'de RawValue)>,
    O: Iterator<Item = (&'de str, QueryValues<'de>)>,
{
    body: B,
    overlay: O,
    pending: Option<Pending<'de>>,
}

impl<'de, B, O> MapAccess<'de> for OverlayMap<'de, B, O>
where
    B: Iterator<Item = (String, &'de RawValue)>,
    O: Iterator<Item = (&'de str, QueryValues<'de>)>,
{
    type Error = JsonError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        if let Some((key, value)) = self.body.next() {
            self.pending = Some(Pending::Raw(value));
            return seed.deserialize(StrDeserializer::<JsonError>::new(&key)).map(Some);
        }
        if let Some((key, value)) = self.overlay.next() {
            self.pending = Some(Pending::Query(value));
            return seed.deserialize(StrDeserializer::<JsonError>::new(key)).map(Some);
        }
        Ok(None)
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
        match self.pending.take() {
            Some(Pending::Raw(raw)) => {
                let mut deserializer = JsonDeserializer::from_str(raw.get());
                seed.deserialize(&mut deserializer)
            }
            Some(Pending::Query(values)) => seed.deserialize(QueryValue { values }),
            None => Err(serde::de::Error::custom("value requested before key")),
        }
    }
}

struct OverlayDeserializer<'de, B, O>
where
    B: Iterator<Item = (String, &'de RawValue)>,
    O: Iterator<Item = (&'de str, QueryValues<'de>)>,
{
    map: OverlayMap<'de, B, O>,
}

impl<'de, B, O> Deserializer<'de> for OverlayDeserializer<'de, B, O>
where
    B: Iterator<Item = (String, &'de RawValue)>,
    O: Iterator<Item = (&'de str, QueryValues<'de>)>,
{
    type Error = JsonError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_map(self.map)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct QueryValue<'de> {
    values: QueryValues<'de>,
}

impl<'de> QueryValue<'de> {
    fn one(self) -> Result<Cow<'de, str>, JsonError> {
        Ok(self.scalar()?.text)
    }

    fn scalar(self) -> Result<QueryScalar<'de>, JsonError> {
        if self.values.len() != 1 {
            return Err(serde::de::Error::custom(
                "a non-repeated query field cannot receive multiple values",
            ));
        }
        Ok(self.values.into_iter().next().expect("length checked above"))
    }
}

macro_rules! deserialize_query_string {
    ($($method:ident),+ $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                StringDeserializer::<JsonError>::new(self.one()?.into_owned()).$method(visitor)
            }
        )+
    };
}

macro_rules! deserialize_query_integer {
    ($(($method:ident, $ty:ty, $visit:ident)),+ $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                let value = self.one()?;
                let parsed = value.parse::<$ty>().map_err(serde::de::Error::custom)?;
                visitor.$visit(parsed)
            }
        )+
    };
}

fn looks_like_noncanonical_number(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|first| first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.'))
        || is_special_float_name(value)
}

pub(crate) fn is_special_float_name(value: &str) -> bool {
    value.eq_ignore_ascii_case("inf") || value.eq_ignore_ascii_case("infinity") || value.eq_ignore_ascii_case("nan")
}

fn visit_query_number<'de, V: Visitor<'de>>(number: Option<f64>, visitor: V) -> Result<V::Value, JsonError> {
    visitor.visit_f64(number.ok_or_else(|| serde::de::Error::custom("number is out of range"))?)
}

impl<'de> Deserializer<'de> for QueryValue<'de> {
    type Error = JsonError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let QueryScalar { text: value, enum_number } = self.scalar()?;
        if let Some(number) = enum_number {
            visitor.visit_i64(i64::from(number))
        } else if let Ok(number) = value.parse::<i64>() {
            visitor.visit_i64(number)
        } else if let Ok(number) = value.parse::<u64>() {
            visitor.visit_u64(number)
        } else if value == "NaN" {
            visitor.visit_f64(f64::NAN)
        } else if value == "Infinity" {
            visitor.visit_f64(f64::INFINITY)
        } else if value == "-Infinity" {
            visitor.visit_f64(f64::NEG_INFINITY)
        } else if let Ok(number) = from_str::<Number>(&value) {
            visit_query_number(number.as_f64(), visitor)
        } else if looks_like_noncanonical_number(&value) {
            Err(serde::de::Error::custom("query number is not in canonical protobuf JSON form"))
        } else {
            visitor.visit_string(value.into_owned())
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.one()?.as_ref() {
            "true" => visitor.visit_bool(true),
            "false" => visitor.visit_bool(false),
            value => Err(serde::de::Error::invalid_value(serde::de::Unexpected::Str(value), &"true or false")),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_string(self.one()?.into_owned())
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_string(self.one()?.into_owned())
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        deserialize_query_float(&self.one()?, visitor, str::parse::<f32>)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        deserialize_query_float(&self.one()?, visitor, str::parse::<f64>)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(QuerySequence {
            values: self.values.into_iter(),
        })
    }

    deserialize_query_integer!(
        (deserialize_i8, i8, visit_i8),
        (deserialize_i16, i16, visit_i16),
        (deserialize_i32, i32, visit_i32),
        (deserialize_i64, i64, visit_i64),
        (deserialize_i128, i128, visit_i128),
        (deserialize_u8, u8, visit_u8),
        (deserialize_u16, u16, visit_u16),
        (deserialize_u32, u32, visit_u32),
        (deserialize_u64, u64, visit_u64),
        (deserialize_u128, u128, visit_u128),
    );
    deserialize_query_string!(
        deserialize_char,
        deserialize_bytes,
        deserialize_byte_buf,
        deserialize_unit,
        deserialize_identifier
    );

    serde::forward_to_deserialize_any! {
        unit_struct newtype_struct tuple tuple_struct map struct enum ignored_any
    }
}

fn deserialize_query_float<'de, T, V>(
    value: &str,
    visitor: V,
    parse: impl FnOnce(&str) -> Result<T, <T as core::str::FromStr>::Err>,
) -> Result<V::Value, JsonError>
where
    T: core::str::FromStr + Into<f64>,
    T::Err: core::fmt::Display,
    V: Visitor<'de>,
{
    let number = match value {
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => {
            from_str::<Number>(value)?;
            let parsed = parse(value).map_err(serde::de::Error::custom)?.into();
            if !parsed.is_finite() {
                return Err(serde::de::Error::custom("float is out of range"));
            }
            parsed
        }
    };
    visitor.visit_f64(number)
}

struct QuerySequence<'de> {
    values: smallvec::IntoIter<[QueryScalar<'de>; 2]>,
}

impl<'de> SeqAccess<'de> for QuerySequence<'de> {
    type Error = JsonError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        self.values
            .next()
            .map(|value| seed.deserialize(QueryValue { values: smallvec![value] }))
            .transpose()
    }
}

enum QueryNode<'de> {
    Map(QueryObject<'de>),
    Leaf(QueryValues<'de>),
}

struct QueryObject<'de> {
    keys: FieldKeys,
    entries: Vec<(Cow<'de, str>, QueryNode<'de>)>,
}

/// The deepest `.`-separated field path a query parameter may name.
///
/// A dotted query key builds one [`QueryNode`] level per segment, and both that
/// build and the matching deserialization descend once per level. The bound
/// keeps an untrusted request from driving that descent past the stack, while
/// staying far above the nesting any real proto message uses.
///
/// Known limitation: a query parameter whose field path nests deeper than this
/// is rejected with `Code::InvalidArgument`, never truncated and never decoded.
/// The cap is fixed and deliberately not configurable — a depth a caller could
/// raise would not bound anything.
const MAX_QUERY_FIELD_DEPTH: usize = 64;

#[test]
fn body_seed_duplicate_error_survives_without_public_reclassification() {
    use serde::de::DeserializeSeed as _;

    let mut deserializer = serde_json::Deserializer::from_str(r#"{"foo_bar":1,"fooBar":2}"#);
    let Err(error) = (BodyTopSeed {
        overrides: None,
        keys: FieldKeys::root(NO_FIELDS),
    })
    .deserialize(&mut deserializer) else {
        panic!("normalized duplicate fields must be rejected");
    };
    assert!(!error.to_string().is_empty());
}
/// The caller checks pair, name, and value budgets before constructing this
/// vector-backed tree; percent-decoding cannot increase the name byte length.
fn decode_tree<T: DeserializeOwned>(body: Option<&[u8]>, query: &[(&str, &str)], lookup: Option<QueryLookup>) -> Result<T, TranscodeError> {
    let body = match body {
        Some(bytes) if !bytes.is_empty() => parse_body(bytes, FieldKeys::root(lookup), None)?.entries,
        _ => Vec::new(),
    };
    decode_tree_entries(body, query, lookup)
}

fn decode_tree_entries<T: DeserializeOwned>(
    body: Vec<(String, &RawValue)>,
    query: &[(&str, &str)],
    lookup: Option<QueryLookup>,
) -> Result<T, TranscodeError> {
    let mut query_root = QueryObject {
        keys: FieldKeys::root(lookup),
        entries: Vec::new(),
    };
    for (key, value) in query {
        insert_query_node(&mut query_root, key, value, MAX_QUERY_FIELD_DEPTH)?;
    }
    T::deserialize(TreeDeserializer { body, query: query_root }).map_err(TranscodeError::deserialize)
}

/// Inserts `value` at the `.`-separated field `path`, descending one level per
/// segment.
///
/// `remaining_depth` is the number of levels still allowed; it starts at
/// [`MAX_QUERY_FIELD_DEPTH`] and is spent one per segment so an untrusted key
/// cannot recurse without bound.
fn insert_query_node<'de>(
    map: &mut QueryObject<'de>,
    path: &'de str,
    value: &'de str,
    remaining_depth: usize,
) -> Result<(), TranscodeError> {
    let Some(remaining_depth) = remaining_depth.checked_sub(1) else {
        return Err(TranscodeError::structure("query parameter field path is nested too deeply"));
    };
    let (segment, tail) = map.keys.split_query_path(path);
    let key = percent::decode_query(segment).ok_or_else(|| TranscodeError::invalid_encoding("query parameter name"))?;
    // Only an unescaped segment can lend its canonical spelling to the tree.
    let borrowed = match key {
        Cow::Borrowed(name) => Some(map.keys.query_key(name)),
        Cow::Owned(_) => None,
    };
    let identity = borrowed.unwrap_or_else(|| map.keys.query_key(&key));
    let existing = map.entries.iter_mut().find(|(name, _)| *name == identity);
    let node = match (tail, existing) {
        (Some(rest), Some((_, QueryNode::Map(children)))) => return insert_query_node(children, rest, value, remaining_depth),
        (None, Some((_, QueryNode::Leaf(values)))) => {
            values.push(map.keys.scalar(&key, query_text(value)?));
            return Ok(());
        }
        (_, Some(_)) => return Err(TranscodeError::structure("query field conflicts with a nested field")),
        (Some(_), None) => QueryNode::Map(QueryObject {
            keys: map.keys.child(&key),
            entries: Vec::new(),
        }),
        (None, None) => QueryNode::Leaf(smallvec![map.keys.scalar(&key, query_text(value)?)]),
    };
    let name = match borrowed {
        Some(name) => Cow::Borrowed(name),
        None if identity == key => key,
        None => Cow::Owned(identity.to_owned()),
    };
    let (_, node) = map.entries.push_mut((name, node));
    if let (Some(rest), QueryNode::Map(children)) = (tail, node) {
        insert_query_node(children, rest, value, remaining_depth)?;
    }
    Ok(())
}

struct TreeDeserializer<'de> {
    body: Vec<(String, &'de RawValue)>,
    query: QueryObject<'de>,
}

impl<'de> Deserializer<'de> for TreeDeserializer<'de> {
    type Error = JsonError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let mut entries = self.body;
        let keys = self.query.keys;
        let mut query = Vec::with_capacity(self.query.entries.len());
        for (key, node) in self.query.entries {
            // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Searching an empty body also returns None but needlessly normalizes the query key")]
            let body = if entries.is_empty() {
                None
            } else {
                let normalized = keys.override_key(&key);
                entries
                    .iter()
                    .position(|(body_key, _)| keys.body_key(body_key) == normalized)
                    .map(|index| entries.remove(index).1)
            };
            query.push((key, node, body));
        }
        visitor.visit_map(TreeMap {
            body: entries.into_iter(),
            query: query.into_iter(),
            pending: None,
        })
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

enum TreePending<'de> {
    Raw(&'de RawValue),
    Node(QueryNode<'de>, Option<&'de RawValue>),
}

struct TreeMap<'de> {
    body: IntoIter<(String, &'de RawValue)>,
    query: IntoIter<(Cow<'de, str>, QueryNode<'de>, Option<&'de RawValue>)>,
    pending: Option<TreePending<'de>>,
}

impl<'de> MapAccess<'de> for TreeMap<'de> {
    type Error = JsonError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        if let Some((key, value)) = self.body.next() {
            self.pending = Some(TreePending::Raw(value));
            return seed.deserialize(StrDeserializer::<JsonError>::new(&key)).map(Some);
        }
        if let Some((key, node, body)) = self.query.next() {
            self.pending = Some(TreePending::Node(node, body));
            return seed.deserialize(StrDeserializer::<JsonError>::new(&key)).map(Some);
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
        match self.pending.take() {
            Some(TreePending::Raw(raw)) => {
                let mut deserializer = JsonDeserializer::from_str(raw.get());
                seed.deserialize(&mut deserializer)
            }
            Some(TreePending::Node(QueryNode::Leaf(values), _)) => seed.deserialize(QueryValue { values }),
            Some(TreePending::Node(QueryNode::Map(query), body)) => {
                let body = match body {
                    None => Vec::new(),
                    Some(raw) if raw.get().trim() == "null" => Vec::new(),
                    Some(raw) => {
                        BodyTopSeed {
                            overrides: None,
                            keys: query.keys,
                        }
                        .deserialize(&mut JsonDeserializer::from_str(raw.get()))?
                        .entries
                    }
                };
                seed.deserialize(TreeDeserializer { body, query })
            }
            None => Err(serde::de::Error::custom("value requested before key")),
        }
    }
}

#[cfg(test)]
const NO_FIELDS: Option<QueryLookup> = None;

#[cfg(test)]
mod tests {
    #[test]
    fn flat_overlay_reports_query_failure_before_body_failure() {
        let result =
            super::try_decode_overlay::<serde_json::Value>(&super::RequestBodyKind::Whole, &[("value", "%ZZ")], b"{", NO_FIELDS).unwrap();
        let error = result.unwrap_err();
        assert_eq!(
            error.to_string(),
            super::TranscodeError::invalid_encoding("query parameter value").to_string()
        );
        assert!(std::error::Error::source(&error).is_none());
    }

    use serde::Deserialize;

    use super::*;
    use crate::codegen_helpers::decode_request;
    use crate::handling::Code;
    use crate::path::{MAX_QUERY_KEY_BYTES, MAX_QUERY_PAIRS};

    #[test]
    fn number_conversion_errors_preserve_code_without_calling_the_visitor() {
        struct NumericVisitor<'a>(&'a std::cell::Cell<usize>);
        impl Visitor<'_> for NumericVisitor<'_> {
            type Value = f64;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a representable query number")
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<f64, E> {
                self.0.set(self.0.get() + 1);
                Ok(v)
            }
        }
        let visits = std::cell::Cell::new(0);
        let error = visit_query_number(None, NumericVisitor(&visits)).unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(visits.get(), 0);
        assert_eq!(
            visit_query_number(Some(-17.25), NumericVisitor(&visits)).unwrap().to_bits(),
            (-17.25f64).to_bits()
        );
        assert_eq!(visits.get(), 1);
    }

    #[test]
    fn duplicate_query_strings_return_the_cardinality_error() {
        let values = smallvec![
            FieldKeys::Manual.scalar("", Cow::Borrowed("first")),
            FieldKeys::Manual.scalar("", Cow::Borrowed("second"))
        ];
        let error = <&str>::deserialize(QueryValue { values }).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Shelf {
        shelf: String,
        theme: String,
    }

    #[test]
    fn all_flat_is_true_only_for_top_level_targets() {
        assert!(all_flat(&[("theme", "history")]));
        assert!(!all_flat(&[("shelf.id", "7")]));
    }

    #[test]
    fn normalized_key_maps_snake_and_camel_to_one_json_name() {
        assert!(matches!(normalized_key("theme"), Cow::Borrowed("theme")));
        assert!(matches!(normalized_key("shelf_name"), Cow::Owned(owned) if owned == "shelfName"));
        assert!(matches!(normalized_key("shelfName"), Cow::Borrowed("shelfName")));
        // Distinct fields a blanket case-fold-and-drop-`_` would have collided.
        assert!(matches!(normalized_key("foobar"), Cow::Borrowed("foobar")));
        assert!(matches!(normalized_key("foo_bar"), Cow::Owned(owned) if owned == "fooBar"));
    }

    #[test]
    fn normalized_key_preserves_multibyte_chars() {
        assert!(matches!(normalized_key("café_bar"), Cow::Owned(owned) if owned == "caféBar"));
    }

    #[test]
    fn large_query_deduplicates_body_entries_through_a_set() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Nine {
            a: String,
            b: String,
            c: String,
            d: String,
            e: String,
            f: String,
            g: String,
            h: String,
            i: String,
        }

        let query = [
            ("a", "qa"),
            ("b", "qb"),
            ("c", "qc"),
            ("d", "qd"),
            ("e", "qe"),
            ("f", "qf"),
            ("g", "qg"),
            ("h", "qh"),
            ("i", "qi"),
        ];
        let decoded: Nine = decode_flat(Some(br#"{"a":"body"}"#), &query, NO_FIELDS).expect("decodes");
        assert_eq!(decoded.a, "qa");
        assert_eq!(decoded.i, "qi");
    }

    #[test]
    fn small_flat_queries_keep_grouping_storage_inline() {
        let query = [
            ("a", "1"),
            ("b", "2"),
            ("c", "3"),
            ("d", "4"),
            ("e", "5"),
            ("f", "6"),
            ("g", "7"),
            ("a", "8"),
        ];
        let (overlay, index) = group_flat_query(&query, NO_FIELDS).expect("query groups");
        assert!(!overlay.spilled());
        assert!(index.is_none());
        assert!(overlay.iter().all(|(_, values)| !values.spilled()));
        assert!(overlay[0].1.iter().map(|value| value.text.as_ref()).eq(["1", "8"]));
    }

    #[test]
    fn large_flat_queries_use_a_hash_index() {
        let query = [
            ("a", "1"),
            ("b", "2"),
            ("c", "3"),
            ("d", "4"),
            ("e", "5"),
            ("f", "6"),
            ("g", "7"),
            ("h", "8"),
            ("i", "9"),
        ];
        let (overlay, index) = group_flat_query(&query, NO_FIELDS).expect("query groups");
        assert!(overlay.spilled());
        assert_eq!(index.expect("large query is indexed").len(), query.len());
    }

    #[test]
    fn repeated_flat_query_does_not_build_a_hash_index() {
        let query = [("tag", "a"); 16];
        let (overlay, index) = group_flat_query(&query, NO_FIELDS).expect("query groups");
        assert_eq!(overlay.len(), 1);
        assert!(index.is_none());
    }

    #[test]
    fn unescaped_query_segments_borrow_generated_json_names() {
        let mut root = QueryObject {
            keys: FieldKeys::root(Some(QueryLookup {
                json_name: |_, key| if key == "book_id" { "record_key" } else { key },
                child: |_, _| None,
                enum_number: |_, _, _| None,
            })),
            entries: Vec::new(),
        };
        insert_query_node(&mut root, "book_id", "first", MAX_QUERY_FIELD_DEPTH).unwrap();
        assert!(matches!(root.entries[0].0, Cow::Borrowed("record_key")));
    }

    #[test]
    fn repeated_escaped_map_keys_reuse_the_first_decoded_buffer() {
        use std::cell::Cell;

        // The enum lookup sees the decoded key before it is stored in the tree.
        thread_local! {
            static DECODED: Cell<*const u8> = const { Cell::new(std::ptr::null()) };
        }
        let mut map = QueryObject {
            keys: FieldKeys::Map {
                id: 1,
                lookup: QueryLookup {
                    json_name: |_, key| key,
                    child: |_, _| None,
                    enum_number: |_, key, _| {
                        DECODED.set(key.as_ptr());
                        None
                    },
                },
            },
            entries: Vec::new(),
        };
        insert_query_node(&mut map, "example%2Ecom", "first", MAX_QUERY_FIELD_DEPTH).unwrap();
        let first = DECODED.get();
        assert_eq!(map.entries[0].0.as_ptr(), first);
        insert_query_node(&mut map, "example%2ecom", "second", MAX_QUERY_FIELD_DEPTH).unwrap();
        assert_eq!(map.entries.len(), 1);
        assert_eq!(map.entries[0].0.as_ptr(), first);
    }

    #[test]
    fn repeated_query_keys_are_presented_as_a_sequence() {
        let decoded: Option<Result<Shelf, _>> = try_decode_overlay(
            &RequestBodyKind::None,
            &[("shelf", "first"), ("theme", "history"), ("shelf", "last")],
            b"",
            NO_FIELDS,
        );
        let _ = decoded.expect("flat query uses overlay").expect_err("duplicate scalar");
    }

    #[test]
    fn repeated_query_values_preserve_their_order() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Tags {
            tag: Vec<String>,
        }

        let decoded: Tags = decode_flat(None, &[("tag", "first"), ("tag", "second")], NO_FIELDS).expect("decodes");
        assert_eq!(
            decoded,
            Tags {
                tag: vec!["first".to_owned(), "second".to_owned()]
            }
        );
    }

    #[test]
    fn try_decode_overlay_takes_the_fast_path_for_flat_inputs() {
        let decoded: Option<Result<Shelf, _>> =
            try_decode_overlay(&RequestBodyKind::None, &[("shelf", "7"), ("theme", "history")], b"", NO_FIELDS);
        let shelf = decoded.expect("flat inputs take the overlay fast path").expect("decodes");
        assert_eq!(
            shelf,
            Shelf {
                shelf: "7".to_owned(),
                theme: "history".to_owned()
            }
        );
    }

    #[test]
    fn try_decode_overlay_handles_dotted_keys_and_declines_an_unoverlaid_field_body() {
        let nested: Option<Result<Shelf, _>> = try_decode_overlay(&RequestBodyKind::None, &[("shelf.id", "7")], b"", NO_FIELDS);
        let _ = nested
            .expect("dotted query uses the tree overlay")
            .expect_err("unknown nested field");

        let field_mapped: Option<Result<Shelf, _>> = try_decode_overlay(&RequestBodyKind::Field("shelf"), &[], b"{}", NO_FIELDS);
        assert!(field_mapped.is_none(), "body-mapped field must fall back to the value path");
    }

    #[test]
    fn a_deeply_nested_query_field_path_is_rejected_instead_of_recursing() {
        // A key deeper than the bound used to recurse once per segment until the
        // stack overflowed and aborted the process.
        let key = vec!["a"; MAX_QUERY_FIELD_DEPTH + 1].join(".");
        let error = decode_tree::<Value>(None, &[(key.as_str(), "1")], NO_FIELDS).expect_err("over-deep field path is rejected");
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());

        // Also cover the public entry point. Native tests retain the far-past-
        // the-bound stack-safety stress; under Miri, one segment beyond the
        // bound reaches the same rejection without interpreting 100,000
        // redundant segments.
        let public_path_depth = if cfg!(miri) { MAX_QUERY_FIELD_DEPTH + 1 } else { 100_000 };
        let key = vec!["a"; public_path_depth].join(".");
        let error =
            decode_request::<Value>(&[(key.as_str(), "1")], b"", RequestBodyKind::None).expect_err("over-deep field path is rejected");
        assert_eq!(error.code(), Code::InvalidArgument);
    }

    #[test]
    fn a_field_path_at_the_depth_bound_is_still_accepted() {
        let key = vec!["a"; MAX_QUERY_FIELD_DEPTH].join(".");
        let decoded: Value = decode_tree(None, &[(key.as_str(), "1")], NO_FIELDS).expect("field path at the depth bound is accepted");
        let mut nested = &decoded;
        for _ in 0..MAX_QUERY_FIELD_DEPTH {
            nested = nested.get("a").expect("each path segment decodes");
        }
        assert_eq!(nested, &serde_json::json!(1));
    }

    #[test]
    fn a_repeated_body_key_is_rejected() {
        let body = br#"{"theme":"first","shelf":"7","theme":"second"}"#;
        let error = try_decode_overlay::<Shelf>(&RequestBodyKind::Whole, &[], body, NO_FIELDS)
            .expect("flat whole-body input takes the overlay path")
            .expect_err("duplicate body fields are rejected");
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn query_does_not_rescue_a_repeated_body_key() {
        let body = br#"{"theme":"first","shelf":"body","theme":"second"}"#;
        let error = decode_flat::<Shelf>(Some(body), &[("shelf", "query")], NO_FIELDS).expect_err("duplicate body fields are rejected");
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn query_overrides_a_body_field_spelled_in_the_other_case() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Options {
            #[serde(alias = "includeArchived")]
            include_archived: bool,
        }

        let body = br#"{"includeArchived":false}"#;
        let decoded: Options =
            decode_flat(Some(body), &[("include_archived", "true")], NO_FIELDS).expect("query overrides camelCase body field");
        assert_eq!(decoded, Options { include_archived: true });

        let body = br#"{"include_archived":false}"#;
        let decoded: Options =
            decode_flat(Some(body), &[("includeArchived", "true")], NO_FIELDS).expect("query overrides snake_case body field");
        assert_eq!(decoded, Options { include_archived: true });
    }

    #[test]
    fn distinct_foobar_and_foo_bar_fields_are_not_conflated() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Fields {
            foobar: String,
            #[serde(alias = "fooBar")]
            foo_bar: String,
        }

        // `foobar` and `foo_bar` (JSON `fooBar`) are distinct proto fields. A
        // query override on `foo_bar` must not drop the unrelated `foobar` body
        // entry, and both body fields must coexist without a duplicate error.
        let body = br#"{"foobar":"body-foobar","fooBar":"body-foo-bar"}"#;
        let decoded: Fields = decode_flat(Some(body), &[("foo_bar", "query-foo-bar")], NO_FIELDS).expect("distinct fields are kept apart");
        assert_eq!(
            decoded,
            Fields {
                foobar: "body-foobar".to_owned(),
                foo_bar: "query-foo-bar".to_owned()
            }
        );
    }

    #[test]
    fn a_body_field_repeated_under_mixed_case_is_rejected() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Options {
            #[serde(alias = "includeArchived")]
            include_archived: bool,
        }

        let body = br#"{"include_archived":false,"includeArchived":true}"#;
        let error = decode_flat::<Options>(Some(body), &[], NO_FIELDS).expect_err("mixed-case duplicate body fields are rejected");
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());

        let error = decode_flat::<Options>(Some(body), &[("includeArchived", "true")], NO_FIELDS)
            .expect_err("a query override must not hide duplicate body fields");
        assert_eq!(error.code(), Code::InvalidArgument);
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn flat_body_filter_rejects_trailing_json_after_overrides() {
        let body = br#"{"shelf":"body","theme":"history"} true"#;
        let error = decode_flat::<Shelf>(Some(body), &[("shelf", "query")], NO_FIELDS).expect_err("trailing body JSON is invalid");
        assert_eq!(error.code(), Code::InvalidArgument);
    }

    #[derive(Debug, PartialEq)]
    enum AnyScalar {
        I64(i64),
        U64(u64),
        F64,
        String(String),
    }

    impl<'de> Deserialize<'de> for AnyScalar {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct AnyVisitor;

            impl Visitor<'_> for AnyVisitor {
                type Value = AnyScalar;

                #[cfg_attr(coverage_nightly, coverage(off))]
                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("a query scalar")
                }

                fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(AnyScalar::I64(v))
                }

                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(AnyScalar::U64(v))
                }

                fn visit_f64<E: serde::de::Error>(self, _value: f64) -> Result<Self::Value, E> {
                    Ok(AnyScalar::F64)
                }

                #[cfg_attr(coverage_nightly, coverage(off))]
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(AnyScalar::String(v.to_owned()))
                }

                fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                    Ok(AnyScalar::String(v))
                }
            }

            deserializer.deserialize_any(AnyVisitor)
        }
    }

    #[test]
    fn query_any_scalar_covers_canonical_value_kinds() {
        #[derive(Debug, Deserialize)]
        struct Scalars {
            i: AnyScalar,
            u: AnyScalar,
            nan: AnyScalar,
            infinity: AnyScalar,
            negative_infinity: AnyScalar,
            decimal: AnyScalar,
            text: AnyScalar,
        }

        let decoded: Scalars = decode_flat(
            None,
            &[
                ("i", "-2"),
                ("u", "9223372036854775808"),
                ("nan", "NaN"),
                ("infinity", "Infinity"),
                ("negative_infinity", "-Infinity"),
                ("decimal", "1.5"),
                ("text", "hello"),
            ],
            NO_FIELDS,
        )
        .expect("canonical scalars decode");
        assert_eq!(decoded.i, AnyScalar::I64(-2));
        assert_eq!(decoded.u, AnyScalar::U64(9_223_372_036_854_775_808));
        assert_eq!(decoded.nan, AnyScalar::F64);
        assert_eq!(decoded.infinity, AnyScalar::F64);
        assert_eq!(decoded.negative_infinity, AnyScalar::F64);
        assert_eq!(decoded.decimal, AnyScalar::F64);
        assert_eq!(decoded.text, AnyScalar::String("hello".to_owned()));
    }

    #[test]
    fn typed_query_scalars_cover_direct_deserializer_methods() {
        #[derive(Debug)]
        struct ViaStr(String);

        impl<'de> Deserialize<'de> for ViaStr {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct StrVisitor;

                impl Visitor<'_> for StrVisitor {
                    type Value = ViaStr;

                    #[cfg_attr(coverage_nightly, coverage(off))]
                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("a string")
                    }

                    #[cfg_attr(coverage_nightly, coverage(off))]
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                        Ok(ViaStr(v.to_owned()))
                    }

                    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                        Ok(ViaStr(v))
                    }
                }

                deserializer.deserialize_str(StrVisitor)
            }
        }

        #[derive(Debug, Deserialize)]
        struct Typed {
            integer: i32,
            boolean: bool,
            character: char,
            float32: f32,
            float64: f64,
            nan: f32,
            infinity: f64,
            negative_infinity: f64,
            optional: Option<i32>,
            via_str: ViaStr,
        }

        let decoded: Typed = decode_flat(
            None,
            &[
                ("integer", "7"),
                ("boolean", "false"),
                ("character", "x"),
                ("float32", "1.25"),
                ("float64", "2.5"),
                ("nan", "NaN"),
                ("infinity", "Infinity"),
                ("negative_infinity", "-Infinity"),
                ("optional", "9"),
                ("via_str", "text"),
            ],
            NO_FIELDS,
        )
        .expect("typed scalars decode");
        assert_eq!(decoded.integer, 7);
        assert!(!decoded.boolean);
        assert_eq!(decoded.character, 'x');
        assert!((decoded.float32 - 1.25).abs() < f32::EPSILON);
        assert!((decoded.float64 - 2.5).abs() < f64::EPSILON);
        assert!(decoded.nan.is_nan());
        assert!(decoded.infinity.is_infinite() && decoded.infinity.is_sign_positive());
        assert!(decoded.negative_infinity.is_infinite() && decoded.negative_infinity.is_sign_negative());
        assert_eq!(decoded.optional, Some(9));
        assert_eq!(decoded.via_str.0, "text");
    }

    #[test]
    fn noncanonical_any_numbers_are_rejected() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "the field is only exercised through failing deserialization")]
        struct One {
            value: AnyScalar,
        }

        let digit_prefixed = decode_flat::<One>(None, &[("value", "1e+")], NO_FIELDS).expect_err("malformed number");
        assert_eq!(digit_prefixed.code(), Code::InvalidArgument);
        assert!(!digit_prefixed.to_string().is_empty());
        let named = decode_flat::<One>(None, &[("value", "inf")], NO_FIELDS).expect_err("noncanonical infinity");
        assert_eq!(named.code(), Code::InvalidArgument);
        assert!(!named.to_string().is_empty());
    }

    #[test]
    fn tree_overlay_covers_optional_nested_values_and_conflicts() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Root {
            nested: Option<Nested>,
        }
        #[derive(Debug, Deserialize, PartialEq)]
        struct Nested {
            value: i32,
        }

        let decoded: Root = decode_tree(None, &[("nested.value", "7")], NO_FIELDS).expect("optional nested query");
        assert_eq!(
            decoded,
            Root {
                nested: Some(Nested { value: 7 })
            }
        );
        let _ = decode_tree::<Root>(Some(b"{"), &[("nested.value", "7")], NO_FIELDS).expect_err("invalid body");
        let _ = decode_tree::<Root>(None, &[("nested.value", "7"), ("nested", "8")], NO_FIELDS).expect_err("conflicting query paths");
    }

    #[test]
    fn dotted_query_overrides_null_nested_body_without_accepting_non_objects() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Root {
            nested: Option<Nested>,
        }
        #[derive(Debug, Deserialize, PartialEq)]
        struct Nested {
            value: i32,
        }

        let expected = Root {
            nested: Some(Nested { value: 7 }),
        };
        let whole: Root = decode_request(&[("nested.value", "7")], br#"{"nested":null}"#, RequestBodyKind::Whole).unwrap();
        assert_eq!(whole, expected);
        let field: Root = decode_request(&[("nested.value", "7")], b"null", RequestBodyKind::Field("nested")).unwrap();
        assert_eq!(field, expected);
        for invalid in [br#""string""#.as_slice(), b"7", b"[]"] {
            let error = decode_request::<Root>(&[("nested.value", "7")], invalid, RequestBodyKind::Field("nested")).unwrap_err();
            assert_eq!(error.code(), Code::InvalidArgument);
        }
    }

    #[test]
    fn dotted_query_has_an_independent_count_and_name_budget() {
        #[derive(Debug, Deserialize)]
        struct Root {
            nested: Nested,
        }
        #[derive(Debug, Deserialize)]
        struct Nested {
            value: Vec<String>,
        }

        let accepted = vec![("nested.value", "7"); MAX_QUERY_PAIRS];
        let decoded: Root = decode_request(&accepted, b"", RequestBodyKind::None).unwrap();
        assert_eq!(decoded.nested.value.len(), MAX_QUERY_PAIRS);

        let rejected = vec![("nested.value", "7"); MAX_QUERY_PAIRS + 1];
        let error = decode_request::<Root>(&rejected, b"", RequestBodyKind::None).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
        let names: Vec<String> = (0..=MAX_QUERY_PAIRS).map(|i| format!("nested.field{i}")).collect();
        let distinct: Vec<_> = names.iter().map(|name| (name.as_str(), "7")).collect();
        let error = decode_request::<Root>(&distinct, b"", RequestBodyKind::None).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
        let pathological = format!("nested.{}", "a".repeat(MAX_QUERY_KEY_BYTES));
        let error = decode_request::<Root>(&[(&pathological, "7")], b"", RequestBodyKind::None).unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
    }

    #[test]
    fn field_overlay_rejects_an_invalid_body() {
        let decoded: Option<Result<Shelf, _>> =
            try_decode_overlay(&RequestBodyKind::Field("shelf"), &[("theme", "history")], b"{", NO_FIELDS);
        let _ = decoded.expect("field query uses overlay").expect_err("invalid field body");
    }

    #[test]
    fn tree_map_rejects_a_value_requested_before_its_key() {
        struct StringSeed;

        impl<'de> DeserializeSeed<'de> for StringSeed {
            type Value = String;

            #[cfg_attr(coverage_nightly, coverage(off))]
            fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
                String::deserialize(deserializer)
            }
        }

        let mut map = TreeMap {
            body: Vec::new().into_iter(),
            query: Vec::new().into_iter(),
            pending: None,
        };
        let error = map.next_value_seed(StringSeed).expect_err("next_key_seed must be called first");
        assert!(!error.to_string().is_empty());
    }
}
