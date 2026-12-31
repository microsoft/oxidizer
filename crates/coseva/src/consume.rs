// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Whole-document read entry points.
//!
//! These functions are the read-side counterparts to [`crate::encode_to_vec`]
//! and its siblings. One call takes a source and returns an iterator over
//! every record, rather than a parser that you drive manually.
//!
//! The functions return iterators instead of collections so each iterator
//! produces and retains only the current decoded record rather than
//! accumulating every row in the document. Additional memory held by the
//! parser depends on its read buffer, the size of the current record, and any
//! retained header or column-mapping state rather than document length alone.
//! Slice entry points borrow caller-owned input, and calling `.collect()`
//! allocates storage for the collected output.
//!
//! Each returned iterator owns its parser and stops yielding (`None`) after
//! the first error. By contrast,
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

use crate::Error;
use crate::config::{FormatOptions, ParseOptions};
use crate::encoding::CsvDecodeOwned;
use crate::format::Dynamic;
use crate::iter::DecodedRecords;
#[cfg(any(test, feature = "serde"))]
use crate::iter::DeserializedRecords;
#[cfg(any(test, feature = "std"))]
use crate::stream::adapters::IoReader;
use crate::stream::adapters::SliceReader;
/// Decode every record of an in-memory document.
///
/// With the default [`Headers::FirstRecord`](crate::config::Headers::FirstRecord)
/// policy shown below, the first row names the columns and the iterator binds
/// target type fields by name. [`Headers::Provided`](crate::config::Headers::Provided)
/// binds by supplied names without consuming a row, and
/// [`Headers::None`](crate::config::Headers::None) keeps every row as data and
/// binds positionally.
///
/// Typed projection skips field conversion for omitted columns, while parsing
/// and any required unescaping still materialize the full CSV record. `T` must
/// own its fields because the parser unescapes escaped fields into scratch
/// storage that the next record reuses. A borrowing type cannot outlive that
/// storage. Deriving [`CsvDecode`](crate::encoding::CsvDecode) as shown below
/// requires the `derive` Cargo feature.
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
/// record. Per-record decoding errors come from the iterator, which stops
/// yielding after the first error.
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
/// The iterator streams one decoded record at a time without accumulating
/// prior rows. Parser memory is governed by its read window, the largest
/// single record, and any retained header or column-mapping state rather than
/// total document length. Deriving [`CsvDecode`](crate::encoding::CsvDecode) as
/// shown below requires the `derive` Cargo feature.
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
/// and I/O errors come from the iterator, which stops yielding after the first
/// error.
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
/// The iterator streams one decoded record at a time without accumulating
/// prior rows, so files larger than memory can be processed in one call.
/// Parser memory is governed by its read window, the largest single record,
/// and any retained header or column-mapping state rather than total file
/// size. Deriving [`CsvDecode`](crate::encoding::CsvDecode) as shown below
/// requires the `derive` Cargo feature.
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
/// record. Per-record decoding and I/O errors come from the iterator, which
/// stops yielding after the first error.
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
/// record. Per-record deserialization errors come from the iterator, which
/// stops yielding after the first error.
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
/// The iterator streams one deserialized record at a time without accumulating
/// prior rows. Parser memory is governed by its read window, the largest
/// single record, and any retained header or column-mapping state rather than
/// total document length.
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
/// deserialization and I/O errors come from the iterator, which stops yielding
/// after the first error.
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
/// The iterator streams one deserialized record at a time without accumulating
/// prior rows. Parser memory is governed by its read window, the largest
/// single record, and any retained header or column-mapping state rather than
/// total file size.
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
/// record. Per-record deserialization and I/O errors come from the iterator,
/// which stops yielding after the first error.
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

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::deserialize_from_slice;
    use crate::config::{FormatOptions, ParseOptions};

    #[derive(Debug, Deserialize, Eq, PartialEq)]
    struct City {
        name: String,
        pop: u32,
    }

    #[test]
    fn deserialize_from_slice_reads_valid_rows_and_rejects_invalid_format() {
        let cities: Vec<City> = deserialize_from_slice(
            b"name,pop\nBoston,650706\nLondon,8982000\n",
            FormatOptions::CSV,
            ParseOptions::new(),
        )
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
        assert_eq!(
            cities,
            [
                City {
                    name: "Boston".to_owned(),
                    pop: 650_706,
                },
                City {
                    name: "London".to_owned(),
                    pop: 8_982_000,
                },
            ]
        );

        let err = deserialize_from_slice::<City, _>(
            b"name,pop\nBoston,650706\n",
            FormatOptions::CSV.delimiter(b'"'),
            ParseOptions::new(),
        )
        .err()
        .unwrap();
        assert!(err.is_configuration());
    }
}
