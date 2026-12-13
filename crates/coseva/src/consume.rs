// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Whole-document read entry points.
//!
//! These functions are the read-side counterparts to [`crate::encode_to_vec`]
//! and its siblings. One call takes a source and returns an iterator over
//! every record, rather than a parser that you drive manually.
//!
//! The functions return iterators instead of collections so resident memory
//! stays proportional to one record for any document size. This matches the
//! streaming behavior on the write side. If you want a collection, call
//! `.collect()`.
//!
//! Each returned iterator owns its parser. By contrast,
//! [`crate::stream::adapters::SliceReader::decoded_records`] borrows the
//! parser, so its iterator cannot outlive the local parser binding.

#[cfg(any(test, feature = "std"))]
use std::fs::File;
#[cfg(any(test, feature = "std"))]
use std::io::Read;
#[cfg(any(test, feature = "std"))]
use std::path::Path;

#[cfg(any(test, feature = "serde"))]
use serde::de::DeserializeOwned;

use crate::config::{FormatOptions, ParseOptions};
use crate::encoding::CsvDecodeOwned;
use crate::error::Error;
use crate::format::Dynamic;
use crate::iter::DecodedRecords;
#[cfg(any(test, feature = "serde"))]
use crate::iter::DeserializedRecords;
#[cfg(any(test, feature = "std"))]
use crate::stream::adapters::IoReader;
use crate::stream::adapters::SliceReader;
/// Decode every record of an in-memory document.
///
/// The header record names the columns, so the iterator binds target type
/// fields by name and materializes only those fields. `T` must own its fields
/// because the parser unescapes escaped fields into scratch storage that the
/// next record reuses. A borrowing type cannot outlive that storage.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use coseva::config::{FormatOptions, ParseOptions};
/// use coseva::decode_from_slice;
/// use coseva::encoding::CsvDecode;
///
/// #[derive(CsvDecode)]
/// struct City {
///     name: String,
///     pop: u32,
/// }
///
/// let cities: Vec<City> = decode_from_slice(
///     b"name,pop\nBoston,650706\nLondon,8982000\n",
///     FormatOptions::CSV,
///     ParseOptions::new(),
/// )?
/// .collect::<Result<_, _>>()?;
///
/// assert_eq!(cities[1].name, "London");
/// # }
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error or a rejected leading BOM before reading any
/// record. Per-record decoding errors come from the iterator.
pub fn decode_from_slice<'input, T, S>(
    input: &'input S,
    format: FormatOptions,
    options: ParseOptions,
) -> Result<impl Iterator<Item = Result<T, Error>> + 'input, Error>
where
    T: CsvDecodeOwned + 'input,
    S: AsRef<[u8]> + ?Sized,
{
    let parser = SliceReader::<Dynamic>::with_options(input, format, options)?;
    Ok(DecodedRecords::new(parser, None))
}

/// Decode every record read from `input`.
///
/// The iterator pulls records one at a time, so resident memory stays flat for
/// any document length.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use std::io::Cursor;
///
/// use coseva::config::{FormatOptions, ParseOptions};
/// use coseva::decode_from_reader;
/// use coseva::encoding::CsvDecode;
///
/// #[derive(CsvDecode)]
/// struct City {
///     name: String,
///     pop: u32,
/// }
///
/// let cities: Vec<City> = decode_from_reader(
///     Cursor::new(b"name,pop\nBoston,650706\n".to_vec()),
///     FormatOptions::CSV,
///     ParseOptions::new(),
/// )?
/// .collect::<Result<_, _>>()?;
///
/// assert_eq!(cities[0].name, "Boston");
/// # }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// This function takes `input` by value. If you must keep the reader, pass
/// `&mut reader` instead because `&mut R` implements [`Read`] wherever
/// `R: Read` does.
///
/// # Errors
///
/// Returns a configuration error before reading any record. Per-record decoding
/// and I/O errors come from the iterator.
#[cfg(any(test, feature = "std"))]
pub fn decode_from_reader<R, T>(
    input: R,
    format: FormatOptions,
    options: ParseOptions,
) -> Result<impl Iterator<Item = Result<T, Error>>, Error>
where
    R: Read,
    T: CsvDecodeOwned,
{
    let parser = IoReader::<R, Dynamic>::with_options(input, format, options)?;
    Ok(DecodedRecords::new(parser, None))
}

/// Open a file and decode every record in it.
///
/// Resident memory stays flat for any file size, so you can read a file larger
/// than memory in one call.
///
/// ```
/// # #[cfg(feature = "derive")] {
/// use coseva::config::{FormatOptions, ParseOptions};
/// use coseva::decode_from_path;
/// use coseva::encoding::CsvDecode;
///
/// #[derive(CsvDecode)]
/// struct City {
///     name: String,
///     pop: u32,
/// }
///
/// let directory = tempfile::tempdir()?;
/// let path = directory.path().join("cities.csv");
/// std::fs::write(&path, b"name,pop\nBoston,650706\n")?;
///
/// let cities: Vec<City> = decode_from_path(&path, FormatOptions::CSV, ParseOptions::new())?
///     .collect::<Result<_, _>>()?;
///
/// assert_eq!(cities[0].pop, 650_706);
/// # }
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error or a file-open error before reading any
/// record. Per-record decoding and I/O errors come from the iterator.
#[cfg(any(test, feature = "std"))]
pub fn decode_from_path<P, T>(
    path: P,
    format: FormatOptions,
    options: ParseOptions,
) -> Result<impl Iterator<Item = Result<T, Error>>, Error>
where
    P: AsRef<Path>,
    T: CsvDecodeOwned,
{
    let parser = IoReader::<File, Dynamic>::from_path(path, format, options)?;
    Ok(DecodedRecords::new(parser, None))
}

/// Deserialize every record of an in-memory document using Serde.
///
/// If your type can derive [`CsvDecode`](crate::encoding::CsvDecode),
/// [`decode_from_slice`] is the faster path.
///
/// ```
/// use coseva::config::{FormatOptions, ParseOptions};
/// use coseva::serde::deserialize_from_slice;
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct City {
///     name: String,
///     pop: u32,
/// }
///
/// let cities: Vec<City> = deserialize_from_slice(
///     b"name,pop\nBoston,650706\nLondon,8982000\n",
///     FormatOptions::CSV,
///     ParseOptions::new(),
/// )?
/// .collect::<Result<_, _>>()?;
///
/// assert_eq!(cities[1].pop, 8_982_000);
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error or a rejected leading BOM before reading any
/// record. Per-record deserialization errors come from the iterator.
#[cfg(any(test, feature = "serde"))]
pub fn deserialize_from_slice<'input, T, S>(
    input: &'input S,
    format: FormatOptions,
    options: ParseOptions,
) -> Result<impl Iterator<Item = Result<T, Error>> + 'input, Error>
where
    T: DeserializeOwned + 'input,
    S: AsRef<[u8]> + ?Sized,
{
    let parser = SliceReader::<Dynamic>::with_options(input, format, options)?;
    Ok(DeserializedRecords::new(parser, None))
}

/// Deserialize every record read from `input` using Serde.
///
/// The iterator pulls records one at a time, so resident memory stays flat for
/// any document length.
///
/// ```
/// use std::io::Cursor;
///
/// use coseva::config::{FormatOptions, ParseOptions};
/// use coseva::serde::deserialize_from_reader;
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct City {
///     name: String,
///     pop: u32,
/// }
///
/// let cities: Vec<City> = deserialize_from_reader(
///     Cursor::new(b"name,pop\nBoston,650706\n".to_vec()),
///     FormatOptions::CSV,
///     ParseOptions::new(),
/// )?
/// .collect::<Result<_, _>>()?;
///
/// assert_eq!(cities[0].pop, 650_706);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// This function takes `input` by value. If you must keep the reader, pass
/// `&mut reader` instead because `&mut R` implements [`Read`] wherever
/// `R: Read` does.
///
/// # Errors
///
/// Returns a configuration error before reading any record. Per-record
/// deserialization and I/O errors come from the iterator.
#[cfg(all(any(test, feature = "std"), any(test, feature = "serde")))]
pub fn deserialize_from_reader<R, T>(
    input: R,
    format: FormatOptions,
    options: ParseOptions,
) -> Result<impl Iterator<Item = Result<T, Error>>, Error>
where
    R: Read,
    T: DeserializeOwned,
{
    let parser = IoReader::<R, Dynamic>::with_options(input, format, options)?;
    Ok(DeserializedRecords::new(parser, None))
}

/// Open a file and deserialize every record in it using Serde.
///
/// Resident memory stays flat for any file size.
///
/// ```
/// use coseva::config::{FormatOptions, ParseOptions};
/// use coseva::serde::deserialize_from_path;
/// use serde::Deserialize;
///
/// #[derive(Deserialize)]
/// struct City {
///     name: String,
///     pop: u32,
/// }
///
/// let directory = tempfile::tempdir()?;
/// let path = directory.path().join("cities.csv");
/// std::fs::write(&path, b"name,pop\nBoston,650706\nDenver,715522\n")?;
///
/// let cities: Vec<City> = deserialize_from_path(&path, FormatOptions::CSV, ParseOptions::new())?
///     .collect::<Result<_, _>>()?;
/// assert_eq!(cities.len(), 2);
/// assert_eq!(cities[1].name, "Denver");
/// assert_eq!(cities[1].pop, 715_522);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error or a file-open error before reading any
/// record. Per-record deserialization and I/O errors come from the iterator.
#[cfg(all(any(test, feature = "std"), any(test, feature = "serde")))]
pub fn deserialize_from_path<P, T>(
    path: P,
    format: FormatOptions,
    options: ParseOptions,
) -> Result<impl Iterator<Item = Result<T, Error>>, Error>
where
    P: AsRef<Path>,
    T: DeserializeOwned,
{
    let parser = IoReader::<File, Dynamic>::from_path(path, format, options)?;
    Ok(DeserializedRecords::new(parser, None))
}
