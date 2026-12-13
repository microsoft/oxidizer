// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// How records are terminated.
///
/// For a worked example, see [`crate::config::FormatOptions`].
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum RecordEnding {
    /// A line feed, optionally preceded by a carriage return.
    #[default]
    Newline,
    /// A carriage return followed by a line feed.
    ///
    /// # Performance
    ///
    /// Both endings scan for the same byte, so this ending stays on the
    /// vectorized path. A pass over each finished record enforces the extra
    /// strictness. That pass costs roughly twice the instructions per record of
    /// [`Newline`](Self::Newline). Prefer `Newline` unless you must reject a
    /// lone `\n`. `Newline` already accepts `\r\n` and strips the carriage
    /// return.
    CrLf,
    /// A specific byte.
    ///
    /// [`Location::line`](crate::Location::line) still counts LF bytes, not
    /// this byte. With `Byte(b'\r')` on input that ends each record with a
    /// lone CR, every error reports line 1. Use
    /// [`Location::record`](crate::Location::record) or the byte offset in
    /// [`Location::byte`](crate::Location::byte) to find the error instead.
    ///
    /// ```
    /// use coseva::config::{FormatOptions, ParseOptions, RecordEnding};
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let format = FormatOptions::CSV.record_ending(RecordEnding::Byte(b'\r'));
    /// let input = b"a\rb\rbad\"record\r";
    /// let mut reader = SliceReader::with_options(input, format, ParseOptions::new())?;
    /// let error = reader
    ///     .byte_records()
    ///     .find_map(Result::err)
    ///     .ok_or_else(|| std::io::Error::other("expected a malformed record"))?;
    ///
    /// // The third record fails, but the line count never moves past 1.
    /// assert_eq!(error.location().line, 1);
    /// assert_eq!(error.location().record, 2);
    /// assert_eq!(error.location().byte, 7);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    Byte(u8),
}

impl RecordEnding {
    pub(crate) const fn byte(self) -> u8 {
        match self {
            Self::Newline | Self::CrLf => b'\n',
            Self::Byte(byte) => byte,
        }
    }
}
