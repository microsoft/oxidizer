// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::fmt;

#[cfg(any(test, feature = "serde"))]
use ::serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
#[cfg(any(test, feature = "serde"))]
use ::serde::ser::SerializeStruct as _;
#[cfg(any(test, feature = "serde"))]
use serde::Deserialize;
#[cfg(any(test, feature = "serde"))]
use serde::Deserializer;
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;
#[cfg(any(test, feature = "serde"))]
use serde::Serializer;
/// Location in a CSV source.
///
/// A [`Location`] with `line == 0` has an unknown CSV source position (see
/// [`Self::is_known`]). It comes from an error without a CSV source, such as
/// configuration validation or calling [`crate::FromBytes`] directly, though it
/// may still carry context such as a field index. Parsers replace it with the
/// real position when such an error passes through them.
///
/// ```
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// // A quoted field spanning three physical lines, then a malformed record.
/// let input = b"note\n\"one\ntwo\nthree\"\nbad\"record\n";
/// let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
/// let _ = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected first record"))?
///     .record()?;
///
/// let mut line = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected second record"))?;
/// let result = line.record();
/// let error = match result {
///     Err(error) => error,
///     Ok(_) => return Err(std::io::Error::other("expected malformed record").into()),
/// };
/// let location = error.location();
///
/// // Lines count physical lines, including those inside quoted fields.
/// assert_eq!(location.line, 5);
/// assert_eq!(location.record, 2);
/// assert_eq!(location.field, 0);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Location {
    /// Byte offset in the input.
    pub byte: usize,
    /// One-based physical line containing `byte`.
    ///
    /// Lines are counted from occurrences of LF (`\n`), including LF bytes
    /// inside quoted fields and the LF half of CRLF.
    pub line: u64,
    /// Zero-based record index.
    pub record: u64,
    /// Zero-based field index.
    pub field: usize,
}

impl Location {
    /// Location of an error raised with no CSV source to point into.
    pub const UNKNOWN: Self = Self {
        byte: 0,
        line: 0,
        record: 0,
        field: 0,
    };

    /// Start of a source before any read.
    pub(crate) const START: Self = Self {
        byte: 0,
        line: 1,
        record: 0,
        field: 0,
    };

    /// Whether this location identifies a position in a CSV source.
    #[must_use]
    #[inline]
    pub const fn is_known(&self) -> bool {
        self.line != 0
    }
}

/// Renders a known location as `byte B, line L, record R, field F`.
///
/// An unknown location renders as `unknown location`.
impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_known() {
            write!(
                f,
                "byte {}, line {}, record {}, field {}",
                self.byte, self.line, self.record, self.field,
            )
        } else {
            f.write_str("unknown location")
        }
    }
}

/// Schema field names in declaration order.
///
/// Numeric map keys handled by `LocationFieldVisitor::visit_u64` are
/// zero-based ordinals into this array and must stay synchronized with
/// `Serialize`, sequence deserialization in `LocationVisitor::visit_seq`, and
/// this table.
#[cfg(any(test, feature = "serde"))]
const LOCATION_FIELDS: &[&str] = &["byte", "line", "record", "field"];

/// Serializes as a struct with the four public fields.
#[cfg(any(test, feature = "serde"))]
impl Serialize for Location {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut location = serializer.serialize_struct("Location", LOCATION_FIELDS.len())?;
        location.serialize_field("byte", &self.byte)?;
        location.serialize_field("line", &self.line)?;
        location.serialize_field("record", &self.record)?;
        location.serialize_field("field", &self.field)?;
        location.end()
    }
}

/// Accepts the four fields as a map or as a sequence in declaration order.
/// Unknown map keys are ignored.
#[cfg(any(test, feature = "serde"))]
impl<'de> Deserialize<'de> for Location {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_struct("Location", LOCATION_FIELDS, LocationVisitor)
    }
}

#[cfg(any(test, feature = "serde"))]
struct LocationVisitor;

#[cfg(any(test, feature = "serde"))]
impl<'de> Visitor<'de> for LocationVisitor {
    type Value = Location;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("struct Location")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Location, A::Error> {
        let missing = |index| de::Error::invalid_length(index, &self);
        let byte = seq.next_element()?.ok_or_else(|| missing(0))?;
        let line = seq.next_element()?.ok_or_else(|| missing(1))?;
        let record = seq.next_element()?.ok_or_else(|| missing(2))?;
        let field = seq.next_element()?.ok_or_else(|| missing(3))?;
        Ok(Location { byte, line, record, field })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Location, A::Error> {
        let (mut byte, mut line, mut record, mut field) = (None, None, None, None);
        while let Some(key) = map.next_key()? {
            match key {
                LocationField::Byte => next_unique(&mut map, &mut byte, "byte")?,
                LocationField::Line => next_unique(&mut map, &mut line, "line")?,
                LocationField::Record => next_unique(&mut map, &mut record, "record")?,
                LocationField::Field => next_unique(&mut map, &mut field, "field")?,
                LocationField::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Location {
            byte: byte.ok_or_else(|| de::Error::missing_field("byte"))?,
            line: line.ok_or_else(|| de::Error::missing_field("line"))?,
            record: record.ok_or_else(|| de::Error::missing_field("record"))?,
            field: field.ok_or_else(|| de::Error::missing_field("field"))?,
        })
    }
}

#[cfg(any(test, feature = "serde"))]
fn next_unique<'de, A: MapAccess<'de>, T: Deserialize<'de>>(
    fields: &mut A,
    slot: &mut Option<T>,
    name: &'static str,
) -> Result<(), A::Error> {
    if slot.is_some() {
        return Err(de::Error::duplicate_field(name));
    }
    *slot = Some(fields.next_value()?);
    Ok(())
}

#[cfg(any(test, feature = "serde"))]
enum LocationField {
    Byte,
    Line,
    Record,
    Field,
    Other,
}

#[cfg(any(test, feature = "serde"))]
impl<'de> Deserialize<'de> for LocationField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_identifier(LocationFieldVisitor)
    }
}

#[cfg(any(test, feature = "serde"))]
struct LocationFieldVisitor;

#[cfg(any(test, feature = "serde"))]
impl Visitor<'_> for LocationFieldVisitor {
    type Value = LocationField;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Location field name")
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<LocationField, E> {
        Ok(match v {
            0 => LocationField::Byte,
            1 => LocationField::Line,
            2 => LocationField::Record,
            3 => LocationField::Field,
            _ => LocationField::Other,
        })
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<LocationField, E> {
        self.visit_bytes(v.as_bytes())
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<LocationField, E> {
        Ok(match v {
            b"byte" => LocationField::Byte,
            b"line" => LocationField::Line,
            b"record" => LocationField::Record,
            b"field" => LocationField::Field,
            _ => LocationField::Other,
        })
    }
}
