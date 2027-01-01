// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native typed CSV conversion.
//!
//! [`CsvDecode`] turns a record into a `T` and [`CsvEncode`] turns a `T` back
//! into a record. They are the layer above the parsers and emitters, which
//! deal only in bytes. Both can be derived, and both are driven by the same
//! `#[csv(...)]` attributes.
//!
//! # Decoding
//!
//! With the `derive` feature, you can derive [`CsvDecode`]. Direct raw-record
//! decoding ([`crate::Record::decode`], [`crate::ByteRecord::decode`], and
//! [`CsvDecode::csv_decode`]) and headerless readers map fields positionally in
//! declaration order. Reader methods with headers available
//! ([`crate::Line::decoded`], [`crate::Line::decode_into`], `decoded_records`,
//! and [`crate::decode_from_slice`]) match fields by name and alias against the
//! headers first. You can annotate fields with `#[csv(...)]` to control that
//! mapping:
//!
//! | Attribute | Effect |
//! |---|---|
//! | `rename = "name"` | Use `name` as the column header instead of the field name |
//! | `default` | Use [`Default::default()`] when the column is absent or empty |
//! | `skip` | Consume no column and decode as [`Default::default()`] |
//! | `parse_with = "fn"` | Call `fn(&[u8]) -> Result<T, E>` where `E: core::error::Error + Send + Sync + 'static` instead of [`DecodeField`] |
//!
//! A column past the end of a short record is missing. Decoding a missing
//! column is an error for text, byte, and numeric fields, so a truncated record
//! never passes for empty values. An `Option<T>` field decodes a missing column
//! as `None`, `default` fills it in, and a `parse_with` function does not run
//! for it.
//!
//! ```
//! # #[cfg(all(feature = "std", feature = "derive"))] {
//! use coseva::config::{FormatOptions, Headers, ParseOptions};
//! use coseva::encoding::CsvDecode;
//! use coseva::stream::adapters::SliceReader;
//!
//! #[derive(Debug)]
//! struct HexError;
//! impl core::fmt::Display for HexError {
//!     fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
//!         f.write_str("field is not a hexadecimal integer")
//!     }
//! }
//! impl core::error::Error for HexError {}
//!
//! fn parse_hex(bytes: &[u8]) -> Result<u32, HexError> {
//!     let text = core::str::from_utf8(bytes).map_err(|_error| HexError)?;
//!     u32::from_str_radix(text.trim_start_matches("0x"), 16).map_err(|_error| HexError)
//! }
//!
//! #[derive(CsvDecode)]
//! struct City {
//!     #[csv(rename = "city_name")]
//!     name: String,
//!     #[csv(default)]
//!     population: u64,
//!     #[csv(parse_with = "parse_hex")]
//!     color: u32,
//!     #[csv(skip)]
//!     visited: bool,
//! }
//!
//! assert_eq!(
//!     <City as CsvDecode>::field_names(),
//!     &["city_name", "population", "color"],
//! );
//!
//! let mut reader = SliceReader::with_options(
//!     b"London,,0x1f\n",
//!     FormatOptions::CSV,
//!     ParseOptions::new().headers(Headers::None),
//! )?;
//! let mut line = reader
//!     .next_line()?
//!     .ok_or_else(|| std::io::Error::other("expected one record"))?;
//! let record = line.record()?;
//! let city = City::csv_decode(&record)?;
//!
//! assert_eq!(city.name, "London");
//! assert_eq!(city.population, 0); // `default` fills the empty column
//! assert_eq!(city.color, 0x1f); // `parse_with` ran instead of `DecodeField`
//! assert!(!city.visited); // `skip` consumed no column
//!
//! # }
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! # Encoding
//!
//! With the `derive` feature, you can derive [`CsvEncode`]. Fields map to CSV
//! columns positionally. You can annotate fields with `#[csv(...)]` to control
//! that mapping:
//!
//! | Attribute | Effect |
//! |---|---|
//! | `rename = "name"` | Use `name` as the column header instead of the field name |
//! | `skip` | Do not emit a column for this field |
//! | `format_with = "fn"` | Call `fn(&T) -> impl AsRef<[u8]>` instead of [`EncodeField`] |
//!
//! ```
//! # #[cfg(all(feature = "std", feature = "derive"))] {
//! use coseva::encoding::{CollectVisitor, CsvEncode};
//!
//! fn format_hex(value: &u32) -> Vec<u8> {
//!     format!("0x{value:02x}").into_bytes()
//! }
//!
//! #[derive(CsvEncode)]
//! struct City {
//!     #[csv(rename = "city_name")]
//!     name: String,
//!     #[csv(format_with = "format_hex")]
//!     color: u32,
//!     #[csv(skip)]
//!     visited: bool,
//! }
//!
//! assert_eq!(<City as CsvEncode>::field_names(), &["city_name", "color"]);
//!
//! let city = City {
//!     name: "London".to_owned(),
//!     color: 0x1f,
//!     visited: true,
//! };
//!
//! let mut visitor = CollectVisitor::new();
//! city.csv_encode(&mut visitor)?;
//!
//! // `skip` emitted no column, and `format_with` replaced `EncodeField`.
//! assert_eq!(visitor.fields(), &[b"London".to_vec(), b"0x1f".to_vec()]);
//! # }
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

mod csv_decode;
mod csv_encode;
mod decode_field;
mod decode_record;
mod encode_field;
mod encode_visitor;

/// Derive [`CsvDecode`](trait@CsvDecode) for a struct.
///
/// Direct raw-record decoding ([`crate::Record::decode`],
/// [`crate::ByteRecord::decode`], and [`CsvDecode::csv_decode`]) and headerless
/// readers decode fields positionally in declaration order. Reader methods with
/// headers available resolve field names and aliases against those headers
/// first. Skipped fields (`#[csv(skip)]`) do not consume a CSV column.
///
/// # Container attributes
///
/// You can annotate the struct with `#[csv(...)]`:
///
/// | Attribute | Effect |
/// |---|---|
/// | `rename_all = "rule"` | Derive every column name from the field name by `rule` |
///
/// The rules match the spellings of Serde: `lowercase`, `UPPERCASE`,
/// `PascalCase`, `camelCase`, `snake_case`, `SCREAMING_SNAKE_CASE`,
/// `kebab-case`, and `SCREAMING-KEBAB-CASE`.
/// An explicit `#[csv(rename = "...")]` on a field takes precedence over the rule.
///
/// # Field attributes
///
/// You can annotate fields with `#[csv(...)]`:
///
/// | Attribute | Effect |
/// |---|---|
/// | `rename = "name"` | Use `name` as the column header instead of the field name |
/// | `alias = "name"` | Also accept `name` as this column during decode. Repeatable. |
/// | `default` | Use [`Default::default()`] when the column is absent or empty |
/// | `skip` | Consume no column and decode as [`Default::default()`] |
/// | `parse_with = "fn"` | Call `fn(&[u8]) -> Result<T, E>` where `E: core::error::Error + Send + Sync + 'static` instead of [`DecodeField`] |
///
/// `#[csv(format_with = "...")]` is accepted, but it affects only [`CsvEncode`](trait@CsvEncode).
///
/// A column past the end of a short record is missing, and decoding it returns an error for text, byte, and numeric fields.
/// An `Option<T>` field decodes a missing column as `None`.
/// `default` fills in a missing column, and a `parse_with` function does not run for it.
///
/// An alias must differ from every CSV field name and from every other alias.
/// A duplicate alias binds one column to two fields and causes a compile error.
///
/// For a worked example, see [`CsvDecode`](trait@CsvDecode).
#[cfg(any(test, feature = "derive"))]
#[doc(inline)]
pub use coseva_macros::CsvDecode;
/// Derive [`CsvEncode`](trait@CsvEncode) for a struct.
///
/// Fields encode positionally to CSV columns in declaration order.
/// Skipped fields (`#[csv(skip)]`) emit no column.
///
/// # Container attributes
///
/// You can annotate the struct with `#[csv(...)]`:
///
/// | Attribute | Effect |
/// |---|---|
/// | `rename_all = "rule"` | Derive every column name from the field name by `rule` |
///
/// The rules match the spellings of Serde: `lowercase`, `UPPERCASE`,
/// `PascalCase`, `camelCase`, `snake_case`, `SCREAMING_SNAKE_CASE`,
/// `kebab-case`, and `SCREAMING-KEBAB-CASE`.
/// An explicit `#[csv(rename = "...")]` on a field takes precedence over the rule.
///
/// # Field attributes
///
/// You can annotate fields with `#[csv(...)]`:
///
/// | Attribute | Effect |
/// |---|---|
/// | `rename = "name"` | Use `name` as the column header instead of the field name |
/// | `skip` | Do not emit a column for this field |
/// | `format_with = "fn"` | Call `fn(&T) -> impl AsRef<[u8]>` instead of [`EncodeField`] |
///
/// `#[csv(default)]` and `#[csv(parse_with = "...")]` are accepted, but they affect only [`CsvDecode`](trait@CsvDecode).
/// `#[csv(alias = "...")]` is rejected because a column is written under one name.
///
/// For a worked example, see [`CsvEncode`](trait@CsvEncode).
#[cfg(any(test, feature = "derive"))]
#[doc(inline)]
pub use coseva_macros::CsvEncode;
#[doc(inline)]
pub use csv_decode::{CsvDecode, CsvDecodeOwned};
pub(crate) use csv_decode::{DecodeNew, DecodeSink};
#[doc(inline)]
pub use csv_encode::CsvEncode;
#[doc(inline)]
pub use decode_field::{DecodeField, decode_field_or_default};
#[doc(hidden)]
pub use decode_record::FusedFields;
#[doc(inline)]
pub use decode_record::{ByteRecordRef, DecodeRecord, MappedRecord};
#[doc(inline)]
pub use encode_field::EncodeField;
#[doc(hidden)]
pub use encode_visitor::RenderedScalar;
#[doc(inline)]
pub use encode_visitor::{CollectVisitor, EncodeVisitor};
