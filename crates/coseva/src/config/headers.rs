// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::ByteRecord;

/// How a parser obtains headers.
///
/// Headers drive name-based lookup and typed decoding. By default, the parser
/// consumes the first record as headers. [`Headers::Provided`] supplies names
/// for a headerless document without consuming a record.
///
/// ```
/// use coseva::ByteRecord;
/// use coseva::config::{FormatOptions, Headers, ParseOptions};
/// use coseva::stream::adapters::SliceReader;
///
/// let names = ByteRecord::from_iter(["city", "population"]);
/// let options = ParseOptions::new().headers(Headers::Provided(names));
/// let mut reader = SliceReader::with_options(b"Boston,650706\n", FormatOptions::CSV, options)?;
///
/// assert_eq!(reader.header_index("population")?, Some(1));
/// assert_eq!(reader.byte_records().count(), 1);
/// # Ok::<(), coseva::Error>(())
/// ```
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum Headers {
    /// Treat every record as data.
    None,
    /// Consume the first record as headers.
    #[default]
    FirstRecord,
    /// Use caller-provided headers without consuming an input record.
    Provided(ByteRecord),
}
