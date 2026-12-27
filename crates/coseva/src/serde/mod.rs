// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Optional Serde compatibility layer.
//!
//! Enable the `serde` Cargo feature to deserialize records and serialize
//! values through Serde. Errors use the unified [`crate::Error`] type of this
//! crate. Whole-document conversion functions and the deserializing iterator
//! live here.
//!
//! # Deserialization
//!
//! Scalars consume one field, tuples map positionally, and named structs map
//! by header when headers are present. Without headers, a tuple, sequence, or
//! struct must consume every field of the record. Leftover fields produce an
//! [`ErrorKind::FieldCountMismatch`](crate::ErrorKind::FieldCountMismatch)
//! error, just like structs mapped by header. The same rule applies when a
//! whole record decodes into a scalar, a unit enum, or a newtype over one of
//! them. The record must hold one field.
//!
//! `()` and unit structs carry no fields, so they ignore the record.
//! With headers, a missing value for a named `Option<T>` field becomes `None`.
//! Positional decoding ends at the last field in the record. A tuple or a
//! headerless struct that expects a trailing `Option<T>` therefore reports a
//! short record unless the visitor supplies a default. Sequences are not padded.
//!
//! In either mode, an explicit NULL under the configured
//! [`Nulls`](crate::config::Nulls) policy becomes `None` for `Option<T>`.
//! Present non-NULL empty bytes are passed to `T`, yielding `Some(T)` if `T`
//! accepts them or an error otherwise. A whole-record `Option<T>` is `None`
//! for a zero-field record or a single-field record whose field is marked as
//! an explicit NULL, and `Some(T)` otherwise. Unit enum variants match field
//! bytes. Nested maps and sequences inside one field are rejected.
//!
//! For a whole record with headers, `deserialize_any` visits a map keyed by
//! header, so untagged and internally tagged enums match fields by name.
//! Without headers, `deserialize_any` visits a sequence of every field. A map
//! (`HashMap`, `BTreeMap`, a flattened struct, or header-backed
//! `deserialize_any`) cannot hold a header name twice; it rejects duplicate
//! headers with [`ErrorKind::DuplicateHeader`](crate::ErrorKind::DuplicateHeader)
//! before visiting row values, even if a short row omits the repeated column.
//! Named structs deserialized through `deserialize_struct` do not run this
//! pre-check and instead forward every column to the struct visitor.
//! For one field, `deserialize_any` yields borrowed `&str` for valid UTF-8 and
//! `&[u8]` otherwise, without type inference.
//!
//! # Serialization
//!
//! Scalars produce one field, and tuples and structs produce one field per
//! element. `None` uses the NULL representation of the format, and unit enums
//! produce the variant name. With automatic headers disabled, nested
//! sequences, tuples, and structs flatten depth-first. Automatic headers
//! require scalar struct fields. Maps and non-unit enum variants are rejected.
//!
//! Serialization tests a complete record before committing any bytes.
//!
//! ```
//! # use bytesbuf::mem::GlobalPool;
//! # use coseva::config::{EmitOptions, FormatOptions, Headers, ParseOptions};
//! # use coseva::format::Csv;
//! # use coseva::stream::adapters::{BytesWriter, SliceReader};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, Deserialize, Serialize, PartialEq)]
//! struct City {
//!     name: String,
//!     population: u64,
//! }
//!
//! let csv = "name,population\nBoston,650706\n";
//! let mut reader = SliceReader::with_options(
//!     csv.as_bytes(),
//!     FormatOptions::CSV,
//!     ParseOptions::new().headers(Headers::FirstRecord),
//! )?;
//! let city: City = reader
//!     .next_line()?
//!     .ok_or_else(|| std::io::Error::other("expected record"))?
//!     .deserialized()?;
//!
//! let memory = GlobalPool::new();
//! let mut out = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
//! out.push_serialized(&city)?;
//! assert_eq!(out.finish_vec()?, b"name,population\nBoston,650706\n");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod deserializer;
mod record;
mod serializer;
mod struct_cache;
#[cfg(test)]
mod tests;

pub(crate) use record::{
    deserialize_byte_record, deserialize_full_record, deserialize_record, serialize_direct, serialize_direct_with_headers,
};
#[cfg(test)]
use record::{deserialize_byte_record_owned, serialize_to_record};
use record::{format_into_record, parse_error, utf8_error};
pub(crate) use struct_cache::StructCache;

#[doc(inline)]
pub use crate::consume::{deserialize_from_path, deserialize_from_reader, deserialize_from_slice};
#[doc(inline)]
pub use crate::generate::{serialize_to_path, serialize_to_vec, serialize_to_writer};
