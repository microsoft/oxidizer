// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{fmt, str};

use ::serde::Deserialize;
#[cfg(test)]
use ::serde::de::DeserializeOwned;
use serde::ser;

#[cfg(test)]
use crate::config::{Dialect, Nulls, Quoting};
use crate::emit::{ByteSink, DirectEncodeFormat};
use crate::format::CsvFormat;
use crate::serde::StructCache;
use crate::serde::deserializer::{CsvDeserializer, for_null_aware_byte_record, for_null_aware_record};
use crate::serde::serializer::{DirectSink, RecordEmit, RecordSerializer};
use crate::{ByteRecord, Error, ErrorKind, Location, Record};
struct RecordFormatter<'a, S: RecordEmit + ?Sized>(&'a mut S);

impl<S: RecordEmit + ?Sized> fmt::Write for RecordFormatter<'_, S> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.extend_bytes(s.as_bytes());
        Ok(())
    }
}

pub(super) fn format_into_record<S: RecordEmit + ?Sized, T: fmt::Display + ?Sized>(sink: &mut S, value: &T) -> Result<(), Error> {
    fmt::write(&mut RecordFormatter(sink), format_args!("{value}"))
        .map_err(|_error| Error::detailed(ErrorKind::Serde, "display value could not be formatted"))
}

/// Builds a structured invalid-UTF-8 field error.
#[cold]
#[inline(never)]
pub(super) fn utf8_error(error: str::Utf8Error) -> Error {
    Error::new(ErrorKind::InvalidUtf8(error), Location::UNKNOWN)
}

/// Builds a field parsing error without including the input, preserving the
/// underlying parse error in [`Error::source`].
pub(super) fn parse_error<E>(ty: &'static str, error: E) -> Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    Error::serde_source(format!("could not parse field as {ty}: {error}"), error)
}

/// Deserializes an owned value from a byte record.
#[cfg(test)]
pub(super) fn deserialize_byte_record_owned<T: DeserializeOwned>(record: &ByteRecord, headers: Option<&StructCache>) -> Result<T, Error> {
    deserialize_byte_record(record, headers)
}

/// Deserializes a potentially borrowing value from a byte record.
pub(crate) fn deserialize_byte_record<'de, T: Deserialize<'de>>(
    record: &'de ByteRecord,
    headers: Option<&'de StructCache>,
) -> Result<T, Error> {
    if record.null_aware() {
        T::deserialize(for_null_aware_byte_record(record, headers))
    } else {
        T::deserialize(CsvDeserializer::new(record.iter(), headers))
    }
}

/// Deserializes a lending record, optionally mapping fields through headers.
pub(crate) fn deserialize_full_record<'de, T: Deserialize<'de>>(record: &Record<'de>, cache: Option<&'de StructCache>) -> Result<T, Error> {
    if record.null_aware {
        T::deserialize(for_null_aware_record(record, cache))
    } else {
        T::deserialize(CsvDeserializer::new(record.iter(), cache))
    }
}

/// Deserializes a lending record positionally.
#[inline]
pub(crate) fn deserialize_record<'de, T: Deserialize<'de>>(record: &Record<'de>) -> Result<T, Error> {
    deserialize_full_record(record, None)
}

#[cfg(test)]
pub(super) fn serialize_to_record<T: ser::Serialize + ?Sized>(value: &T, record: &mut ByteRecord, allow_nested: bool) -> Result<(), Error> {
    record.clear();
    let mut ser = RecordSerializer::headerless(record, allow_nested);
    value.serialize(&mut ser)?;
    Ok(())
}

/// Serialize `value` as a record and frame each field straight into `output`.
///
/// Fields never stage in an intermediate record. Each field is quoted, escaped,
/// and written into `output` as it arrives. Incremental fields reuse `scratch`.
/// On success, this writes the record terminator and returns the field count.
/// On error, the caller truncates `output` back to where the record began so
/// nothing remains.
pub(crate) fn serialize_direct<T, F, B>(
    value: &T,
    output: &mut B,
    format: DirectEncodeFormat,
    scratch: &mut Vec<u8>,
    allow_nested: bool,
) -> Result<usize, Error>
where
    T: ser::Serialize + ?Sized,
    F: CsvFormat,
    B: ByteSink,
{
    let mut sink: DirectSink<'_, '_, F, B> = DirectSink::new(output, format, scratch);
    value.serialize(&mut RecordSerializer::headerless(&mut sink, allow_nested))?;
    Ok(sink.finish())
}

/// Serialize `value` directly and collect struct field names into `headers`.
///
/// This is the once-per-document header path. The data record frames into
/// `output` while its field names accumulate in `headers`, so the caller can
/// splice a header row ahead of it. Returns whether the value was a named
/// struct (which has a header row) and the field count of the data record. On
/// error, the caller truncates `output` back to the record start.
pub(crate) fn serialize_direct_with_headers<T, F, B>(
    value: &T,
    output: &mut B,
    format: DirectEncodeFormat,
    scratch: &mut Vec<u8>,
    headers: &mut ByteRecord,
) -> Result<(bool, usize), Error>
where
    T: ser::Serialize + ?Sized,
    F: CsvFormat,
    B: ByteSink,
{
    headers.clear();
    let mut sink: DirectSink<'_, '_, F, B> = DirectSink::new(output, format, scratch);
    let named = {
        let mut ser = RecordSerializer::with_headers(&mut sink, headers);
        value.serialize(&mut ser)?;
        ser.is_named()
    };
    Ok((named, sink.finish()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    struct FailingDisplay;

    impl fmt::Display for FailingDisplay {
        fn fmt(&self, _formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    #[derive(serde::Deserialize, PartialEq, Debug)]
    struct Pair {
        a: String,
        b: u32,
    }

    #[test]
    fn test_record_serde_functions() {
        let mut br = ByteRecord::new();
        br.push_field(b"foo");
        br.push_field(b"42");

        let pair_owned: Pair = deserialize_byte_record_owned(&br, None).unwrap();
        assert_eq!(
            pair_owned,
            Pair {
                a: "foo".to_string(),
                b: 42
            }
        );

        let pair_borrowed: Pair = deserialize_byte_record(&br, None).unwrap();
        assert_eq!(
            pair_borrowed,
            Pair {
                a: "foo".to_string(),
                b: 42
            }
        );

        let mut parser = crate::stream::adapters::SliceReader::<crate::format::Csv>::new(
            b"foo,42\n",
            crate::config::ParseOptions::new().headers(crate::config::Headers::None),
        )
        .unwrap();
        let mut line = parser.next_line().unwrap().unwrap();
        let rec = line.record().unwrap();

        let pair_rec: Pair = deserialize_record(&rec).unwrap();
        assert_eq!(
            pair_rec,
            Pair {
                a: "foo".to_string(),
                b: 42
            }
        );

        let pair_full: Pair = deserialize_full_record(&rec, None).unwrap();
        assert_eq!(
            pair_full,
            Pair {
                a: "foo".to_string(),
                b: 42
            }
        );

        // serialize_to_record error path
        let mut map = HashMap::new();
        map.insert("k", "v");
        assert!(serialize_to_record(&map, &mut br, false).is_err());
    }

    #[test]
    fn formatting_failures_keep_their_diagnostic() {
        let mut record = ByteRecord::new();
        let error = format_into_record(&mut record, &FailingDisplay).expect_err("the failing formatter must be reported");
        assert_eq!(error.kind(), ErrorKind::Serde);
        assert!(
            error.to_string().contains("display value could not be formatted"),
            "unexpected diagnostic: {error}"
        );
    }

    #[test]
    fn header_serialization_rejects_nested_struct_fields() {
        #[derive(serde::Serialize)]
        struct Inner {
            value: u32,
        }

        #[derive(serde::Serialize)]
        struct Outer {
            inner: Inner,
        }

        let mut output = Vec::new();
        let mut scratch = Vec::new();
        let mut headers = ByteRecord::new();
        let result = serialize_direct_with_headers::<_, crate::format::Csv, _>(
            &Outer { inner: Inner { value: 7 } },
            &mut output,
            DirectEncodeFormat::new(Dialect::default(), Quoting::Necessary, Nulls::None),
            &mut scratch,
            &mut headers,
        );

        let error = result.expect_err("nested fields are not valid with automatic headers");
        assert_eq!(error.kind(), ErrorKind::Serde);
        assert!(error.to_string().contains("structs are not supported"));
    }
}
