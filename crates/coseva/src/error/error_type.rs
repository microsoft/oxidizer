// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::borrow::Cow;
#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::error::Error as StdError;
use core::{fmt, result, str};
#[cfg(any(test, feature = "std"))]
use std::backtrace::{Backtrace, BacktraceStatus};
#[cfg(any(any(test, feature = "std"), test))]
use std::borrow::Cow;
#[cfg(any(test, feature = "std"))]
use std::io;

#[cfg(any(test, feature = "serde"))]
use serde::de;
#[cfg(any(test, feature = "serde"))]
use serde::ser;

use super::{ErrorKind, Location};
#[derive(Clone, Debug)]
enum ErrorSource {
    None,
    #[cfg(any(test, feature = "std"))]
    Io(Arc<io::Error>),
    /// Human-readable detail with no underlying error.
    ///
    /// Carries a `Cow` so a static explanation does not allocate while a
    /// runtime message, such as `custom` in Serde, can own its text.
    Detail(Cow<'static, str>),
    Custom(Arc<dyn StdError + Send + Sync>),
}

/// The error type for every fallible operation in this crate.
///
/// An error reports what failed through [`kind`](Self::kind) and where it failed through [`location`](Self::location): byte offset, line, record, and field.
/// When a typed decode fails, [`field_name`](Self::field_name) also names the target field.
///
/// Match on [`ErrorKind`] when your code reacts to the failure category.
/// Use [`Display`](core::fmt::Display), which includes the position, when you only report the error.
///
/// `Display` describes this error alone.
/// When another error caused it (such as `std::io::Error` or a field conversion error), [`source`](core::error::Error::source) returns that cause instead of repeating it in the message.
/// A reporter that walks the error chain therefore prints the cause once.
/// Text taken from the input, such as a header name, prints with control characters escaped so a crafted header cannot forge a log line.
///
/// With the `std` feature, an error also captures a call stack that `backtrace` returns.
/// As with `std::backtrace::Backtrace::capture`, capture stays off unless `RUST_LIB_BACKTRACE` or `RUST_BACKTRACE` enables it.
/// `Display` appends the trace only when capture ran.
///
/// ```
/// use coseva::ErrorKind;
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// let mut reader = SliceReader::<Csv>::new(b"city\nBos\"ton\n", ParseOptions::new())?;
/// let mut line = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
/// let result = line.record();
/// let error = match result {
///     Err(error) => error,
///     Ok(_) => {
///         return Err(std::io::Error::other(
///             "expected a quote inside an unquoted field to be rejected",
///         )
///         .into());
///     }
/// };
///
/// assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
/// assert_eq!(error.location().line, 2);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
pub struct Error(Box<ErrorRepr>);

#[derive(Debug)]
struct ErrorRepr {
    kind: ErrorKind,
    location: Location,
    /// Name of the target field, when a typed conversion knows one.
    field_name: Option<Cow<'static, str>>,
    source: ErrorSource,
    #[cfg(any(test, feature = "std"))]
    backtrace: Backtrace,
}

impl Error {
    // Kept out of line so that capturing the backtrace stays off the paths
    // that only might fail.
    #[cold]
    #[inline(never)]
    fn from_parts(kind: ErrorKind, location: Location, source: ErrorSource) -> Self {
        Self(Box::new(ErrorRepr {
            kind,
            location,
            field_name: None,
            source,
            #[cfg(any(test, feature = "std"))]
            backtrace: Backtrace::capture(),
        }))
    }

    /// Build a speculative streaming-window error that the caller discards before returning to user code.
    /// Skips backtrace capture.
    #[cold]
    #[inline(never)]
    pub(crate) fn speculative(kind: ErrorKind, location: Location) -> Self {
        Self(Box::new(ErrorRepr {
            kind,
            location,
            field_name: None,
            source: ErrorSource::None,
            #[cfg(any(test, feature = "std"))]
            backtrace: Backtrace::disabled(),
        }))
    }

    /// Build an error against a field with no known source position.
    ///
    /// Typed decoding raises this error from a record, which knows the field index and target name but not the input position of the record.
    /// A parser supplies the rest through [`Self::at`].
    #[must_use]
    #[cold]
    #[inline(never)]
    pub(crate) fn field(kind: ErrorKind, index: usize, name: Option<&'static str>) -> Self {
        let mut error = Self::from_parts(
            kind,
            Location {
                field: index,
                ..Location::UNKNOWN
            },
            ErrorSource::None,
        );
        error.0.field_name = name.map(Cow::Borrowed);
        error
    }

    /// Name the target field this error is about.
    #[must_use]
    pub(crate) fn with_field_name(mut self, name: impl Into<Cow<'static, str>>) -> Self {
        self.0.field_name = Some(name.into());
        self
    }

    pub(crate) fn new(kind: ErrorKind, location: Location) -> Self {
        Self::from_parts(kind, location, ErrorSource::None)
    }

    /// Build an error for a session canceled after an undrained operation was dropped.
    #[must_use]
    pub(crate) fn cancelled(location: Location) -> Self {
        Self::new(ErrorKind::Cancelled, location)
    }

    /// Build an error explained by a message rather than by a nested error.
    #[must_use]
    pub(crate) fn detailed(kind: ErrorKind, detail: impl Into<Cow<'static, str>>) -> Self {
        Self::from_parts(kind, Location::UNKNOWN, ErrorSource::Detail(detail.into()))
    }

    #[cfg(any(test, feature = "std"))]
    pub(crate) fn io(error: io::Error, location: Location) -> Self {
        Self::from_parts(ErrorKind::Io(error.kind()), location, ErrorSource::Io(Arc::new(error)))
    }

    #[cfg(any(test, feature = "std"))]
    #[inline]
    pub(crate) fn io_at_start(error: io::Error) -> Self {
        Self::io(error, Location::START)
    }

    pub(crate) fn utf8(error: str::Utf8Error, index: usize, mut location: Location) -> Self {
        location.field = index;
        Self::from_parts(ErrorKind::InvalidUtf8(error), location, ErrorSource::None)
    }

    /// Adopt an arbitrary [`crate::FromBytes`] failure at `location`.
    ///
    /// A conversion that reports an [`ErrorKind`] keeps it, which every built-in conversion does.
    /// Any other error belongs to the target type, so this method keeps it as the source and classifies the error as [`ErrorKind::InvalidValue`].
    pub(crate) fn from_conversion<E>(error: E, mut location: Location, index: usize) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        location.field = index;
        Self::from_boxed_conversion(Box::from(error), location)
    }

    fn from_boxed_conversion(error: Box<dyn StdError + Send + Sync>, location: Location) -> Self {
        match error.downcast::<ErrorKind>() {
            Ok(kind) => Self::from_parts(*kind, location, ErrorSource::None),
            Err(source) => Self::from_parts(ErrorKind::InvalidValue, location, ErrorSource::Custom(Arc::from(source))),
        }
    }

    /// Adopt a `parse_with` conversion failure from generated decode code.
    ///
    /// `#[derive(CsvDecode)]` generates calls to this constructor for `#[csv(parse_with = "...")]` fields.
    /// It keeps the custom error as a boxed source or unwraps an [`ErrorKind`] without allocating, and records the field index and static name.
    /// This constructor is not part of the stable API.
    ///
    /// ```
    /// use coseva::Error;
    ///
    /// #[derive(Debug)]
    /// struct BadColor;
    /// impl core::fmt::Display for BadColor {
    ///     fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
    ///         f.write_str("not a recognized color")
    ///     }
    /// }
    /// impl core::error::Error for BadColor {}
    ///
    /// let error = Error::from_field_conversion(BadColor, 2, "color");
    /// assert_eq!(error.field_name(), Some("color"));
    /// assert_eq!(error.location().field, 2);
    /// ```
    #[doc(hidden)]
    #[must_use]
    pub fn from_field_conversion<E>(error: E, index: usize, name: &'static str) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        Self::from_conversion(error, Location::UNKNOWN, index).with_field_name(name)
    }

    /// Record the field index for this error and leave the rest of the location unknown.
    ///
    /// Serde reports positional field failures before a parser supplies the byte and line position of the record.
    /// [`Self::at`] fills in those fields later while keeping this index.
    #[cfg(any(test, feature = "serde"))]
    #[must_use]
    pub(crate) fn with_field_index(mut self, index: usize) -> Self {
        self.0.location.field = index;
        self
    }

    /// Give a field-only error the position of the record carrying it.
    ///
    /// This keeps the field index from the conversion and copies every other field from `location`.
    pub(crate) fn at(mut self, location: Location) -> Self {
        let field = self.0.location.field;
        self.0.location = Location { field, ..location };
        self
    }

    #[cfg(any(test, feature = "std"))]
    #[cfg(test)]
    fn relocate(&mut self, byte_offset: usize, line: u64, record: u64) {
        let location = &mut self.0.location;
        location.byte = location.byte.saturating_add(byte_offset);
        location.line = location.line.saturating_add(line.saturating_sub(1));
        location.record = record;
    }

    pub(crate) fn rebase_stream_window(&mut self, byte_offset: usize) {
        let location = &mut self.0.location;
        location.byte = location.byte.saturating_add(byte_offset);
    }

    /// Error category.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.0.kind
    }

    /// Whether an input or output operation failed.
    #[cfg(any(test, feature = "std"))]
    #[must_use]
    pub const fn is_io(&self) -> bool {
        matches!(self.kind(), ErrorKind::Io(_))
    }

    /// Whether a text operation encountered invalid UTF-8.
    #[must_use]
    pub const fn is_utf8(&self) -> bool {
        matches!(self.kind(), ErrorKind::InvalidUtf8(_))
    }

    /// Whether parser or emitter configuration was rejected.
    #[must_use]
    pub const fn is_configuration(&self) -> bool {
        matches!(self.kind(), ErrorKind::Configuration)
    }

    /// Whether the session was canceled after an undrained operation was dropped.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.kind(), ErrorKind::Cancelled)
    }

    /// Whether CSV framing, escaping, or a required record ending is invalid.
    ///
    /// Resource limits, field counts, and value conversions are not syntax errors.
    #[must_use]
    pub const fn is_syntax(&self) -> bool {
        matches!(
            self.kind(),
            ErrorKind::RejectedBom
                | ErrorKind::UnterminatedQuotedField
                | ErrorKind::UnexpectedQuote
                | ErrorKind::UnexpectedByteAfterQuote(_)
                | ErrorKind::InvalidEscape(_)
                | ErrorKind::InvalidRecordEnding(_)
                | ErrorKind::UnterminatedRecord
        )
    }

    /// Error location.
    #[must_use]
    pub const fn location(&self) -> Location {
        self.0.location
    }

    /// Typed target field name, when available.
    #[must_use]
    pub fn field_name(&self) -> Option<&str> {
        match &self.0.field_name {
            Some(name) => Some(name.as_ref()),
            None => None,
        }
    }

    /// Recover the underlying I/O error, if this was an I/O failure.
    #[must_use]
    #[cfg(any(test, feature = "std"))]
    pub fn into_io_error(self) -> Option<io::Error> {
        match self.0.source {
            ErrorSource::Io(error) => {
                Some(Arc::try_unwrap(error).unwrap_or_else(|shared| io::Error::new(shared.kind(), alloc::format!("{shared}"))))
            }
            ErrorSource::None | ErrorSource::Custom(_) | ErrorSource::Detail(_) => None,
        }
    }

    /// The call stack at the point this error was raised.
    ///
    /// Captured as [`Backtrace::capture`] does, so its
    /// [`status`](Backtrace::status) is [`BacktraceStatus::Disabled`] unless
    /// `RUST_LIB_BACKTRACE` or `RUST_BACKTRACE` asks for traces.
    ///
    /// ```
    /// use std::backtrace::BacktraceStatus;
    ///
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let mut reader = SliceReader::<Csv>::new(b"city\nBos\"ton\n", ParseOptions::new())?;
    /// let mut line = reader
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let Err(error) = line.record() else {
    ///     return Err(std::io::Error::other("expected the stray quote to be rejected").into());
    /// };
    ///
    /// if error.backtrace().status() == BacktraceStatus::Captured {
    ///     assert!(error.to_string().contains("Stack backtrace"));
    /// }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    #[must_use = "this only borrows the backtrace the error captured"]
    #[cfg(any(test, feature = "std"))]
    pub fn backtrace(&self) -> &Backtrace {
        &self.0.backtrace
    }
}

impl Clone for Error {
    fn clone(&self) -> Self {
        Self(Box::new(ErrorRepr {
            kind: self.0.kind,
            location: self.0.location,
            field_name: self.0.field_name.clone(),
            source: self.0.source.clone(),
            #[cfg(any(test, feature = "std"))]
            backtrace: Backtrace::disabled(),
        }))
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Flattened, so boxing the payload does not show up in output.
        f.debug_struct("Error")
            .field("kind", &self.0.kind)
            .field("location", &self.0.location)
            .field("source", &self.0.source)
            .finish()
    }
}

impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        self.0.kind == other.0.kind && self.0.location == other.0.location
    }
}

impl Eq for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.location.is_known() {
            write!(f, "CSV error at {}: ", self.0.location)?;
        }
        if let Some(name) = &self.0.field_name {
            write!(f, "field {}: ", Escaped(name))?;
        }
        // An `Io` or `Custom` cause is reported through `source`, so only the
        // kind summarizes it here.
        if let ErrorSource::Detail(detail) = &self.0.source {
            write!(f, "{}", Escaped(detail))?;
        } else {
            write!(f, "{}", self.0.kind)?;
        }
        #[cfg(any(test, feature = "std"))]
        if self.0.backtrace.status() == BacktraceStatus::Captured {
            write!(f, "\n\nStack backtrace:\n{}", self.0.backtrace)?;
        }
        Ok(())
    }
}

/// Text that came from the input, written with its control characters escaped.
///
/// A header name or a message quoting a field can carry a line break or a
/// terminal escape sequence. Written raw into a log, the first forges a line
/// and the second can rewrite what a terminal shows. Every other character,
/// including quotes and backslashes, is written as is, so ordinary text reads
/// exactly as it was given.
struct Escaped<'a>(&'a str);

impl Escaped<'_> {
    /// Whether `ch` is a C0 or C1 control, DEL, or a Unicode bidirectional
    /// control that can reorder how the rest of a line is displayed.
    const fn must_escape(ch: char) -> bool {
        matches!(
            ch,
            '\0'..='\u{1f}'
                | '\u{7f}'..='\u{9f}'
                | '\u{61c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
    }
}

impl fmt::Display for Escaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut rest = self.0;
        while let Some(at) = rest.find(Self::must_escape) {
            let (plain, tail) = rest.split_at(at);
            f.write_str(plain)?;
            let mut chars = tail.chars();
            let ch = chars.next().expect("a matched character starts the tail");
            write!(f, "{}", ch.escape_default())?;
            // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
            rest = chars.as_str();
        }
        f.write_str(rest)
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match &self.0.source {
            ErrorSource::None => None,
            #[cfg(any(test, feature = "std"))]
            ErrorSource::Io(error) => Some(error.as_ref()),
            ErrorSource::Detail(_) => None,
            ErrorSource::Custom(error) => Some(error.as_ref()),
        }
    }
}

/// Adopt an I/O error with no position in a CSV source, such as one on an index file or output sink.
/// This conversion lets `?` propagate those errors.
///
/// The resulting error has [`kind`](Error::kind) set to [`ErrorKind::Io`] with the same I/O kind and [`location`](Error::location) set to [`Location::UNKNOWN`].
/// The original I/O error stays in [`source`](core::error::Error::source), and [`into_io_error`](Error::into_io_error) returns it.
/// An I/O error from a parser reading its source does not use this conversion because it carries the position of the parser.
///
/// ```
/// use std::io::{self, Read};
///
/// use coseva::{ErrorKind, Location};
///
/// // `?` turns the I/O error into a `coseva::Error`.
/// fn first_byte(mut source: impl Read) -> coseva::Result<u8> {
///     let mut byte = [0];
///     source.read_exact(&mut byte)?;
///     Ok(byte[0])
/// }
///
/// assert_eq!(first_byte(&b"a"[..])?, b'a');
/// let Err(error) = first_byte(io::empty()) else {
///     return Err(io::Error::other("expected an empty source to fail").into());
/// };
/// assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::UnexpectedEof));
/// assert_eq!(error.location(), Location::UNKNOWN);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[cfg(any(test, feature = "std"))]
impl From<io::Error> for Error {
    #[inline]
    fn from(error: io::Error) -> Self {
        Self::io(error, Location::UNKNOWN)
    }
}

/// Result type used by CSV operations.
/// Convenience alias for a [`result::Result`] whose default error is [`Error`].
///
/// For a worked example, see [`Error`].
pub type Result<T, E = Error> = result::Result<T, E>;

#[cfg(any(test, feature = "serde"))]
impl de::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::detailed(ErrorKind::Serde, msg.to_string())
    }

    fn missing_field(field: &'static str) -> Self {
        Self::detailed(ErrorKind::Serde, "missing record field").with_field_name(field)
    }

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        Self::detailed(ErrorKind::Serde, format!("unknown field `{field}`"))
    }
}

#[cfg(any(test, feature = "serde"))]
impl ser::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::detailed(ErrorKind::Serde, msg.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::error;

    use super::*;
    #[test]
    fn display_propagates_sink_failures_in_plain_escaped_and_backtrace_output() {
        use core::fmt::Write as _;

        struct Refusing<'a>(&'a str);
        impl fmt::Write for Refusing<'_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if s.contains(self.0) { Err(fmt::Error) } else { Ok(()) }
            }
        }

        let detailed = Error::detailed(ErrorKind::Decode, "plain\nmessage");
        assert_eq!(write!(Refusing("plain"), "{detailed}"), Err(fmt::Error));
        assert_eq!(write!(Refusing("\\"), "{detailed}"), Err(fmt::Error));
        let plain = Error::new(ErrorKind::ParserFailed, Location::UNKNOWN);
        assert_eq!(write!(Refusing("parser stopped"), "{plain}"), Err(fmt::Error));
        assert_eq!(plain.to_string(), "parser stopped after an earlier error");
        #[cfg(any(test, feature = "std"))]
        {
            let mut captured = plain;
            captured.0.backtrace = Backtrace::force_capture();
            assert_eq!(write!(Refusing("\n\nStack backtrace:"), "{captured}"), Err(fmt::Error));
        }
    }

    #[test]
    fn test_error_methods() {
        let err = Error::from_conversion(ErrorKind::InvalidValue, Location::UNKNOWN, 1);
        assert_eq!(err.kind(), ErrorKind::InvalidValue);
        assert_eq!(err.location().field, 1);

        let err_field = Error::field(ErrorKind::InvalidValue, 2, Some("f1"));
        assert_eq!(err_field.field_name(), Some("f1"));
        let err_field_none = Error::field(ErrorKind::InvalidValue, 2, None);
        assert_eq!(err_field_none.field_name(), None);

        #[cfg(any(test, feature = "std"))]
        {
            let io_err = Error::io_at_start(io::Error::new(io::ErrorKind::NotFound, "cities.csv is gone"));
            assert_eq!(io_err.location(), Location::START);
            let shown = format!("{io_err}");
            assert!(shown.ends_with(": input or output failed: entity not found"), "{shown}");
            let cause = error::Error::source(&io_err).map(ToString::to_string);
            assert_eq!(cause.as_deref(), Some("cities.csv is gone"));
            assert!(io_err.into_io_error().is_some());
            let io_err2 = Error::io(io::Error::new(io::ErrorKind::NotFound, "not found"), Location::UNKNOWN);
            assert!(error::Error::source(&io_err2).is_some());
        }

        let named = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN).with_field_name("my_field");
        assert_eq!(named.field_name(), Some("my_field"));
        let named_str = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN).with_field_name(String::from("owned_field"));
        assert_eq!(named_str.field_name(), Some("owned_field"));

        // Error fmt and equality
        let err2 = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN);
        let err3 = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN);
        assert_eq!(err2, err3);
        assert!(error::Error::source(&err2).is_none());
        let _ = format!("{err2:?}");
        let _ = format!("{err2}");
        let _ = format!("{named}");

        // Error source
        let custom_err = Error::from_conversion(io::Error::other("custom"), Location::UNKNOWN, 0);
        assert!(error::Error::source(&custom_err).is_some());
        assert!(!format!("{custom_err}").contains("custom"));
        let detailed_err = Error::detailed(ErrorKind::Serde, "detailed error");
        assert!(error::Error::source(&detailed_err).is_none());
        assert!(format!("{detailed_err}").contains("detailed error"));
        #[cfg(any(test, feature = "std"))]
        assert!(detailed_err.into_io_error().is_none());

        // from_field_conversion
        let field_conv_err = Error::from_field_conversion(io::Error::other("custom"), 2, "my_field");
        assert_eq!(field_conv_err.field_name(), Some("my_field"));

        // utf8 constructor
        let invalid_bytes = vec![0xff];
        let utf8_err = str::from_utf8(&invalid_bytes).unwrap_err();
        let err_utf8 = Error::utf8(utf8_err, 1, Location::UNKNOWN);
        assert_eq!(err_utf8.location().field, 1);

        // with_field_index and relocate
        #[cfg(any(test, feature = "serde"))]
        {
            use serde::de::Error as DeError;
            use serde::ser::Error as SerError;

            let indexed = Error::new(ErrorKind::Serde, Location::UNKNOWN).with_field_index(3);
            assert_eq!(indexed.location().field, 3);
            let missing = Error::missing_field("foo");
            assert_eq!(missing.field_name(), Some("foo"));
            let unknown = Error::unknown_field("bar", &["foo"]);
            assert!(format!("{unknown}").contains("unknown field `bar`"));
            let de_custom_args = <Error as DeError>::custom(format_args!("de err {}", 123));
            assert!(format!("{de_custom_args}").contains("de err 123"));
            let de_custom_str = <Error as DeError>::custom("de err str");
            assert!(format!("{de_custom_str}").contains("de err str"));
            let ser_custom = <Error as SerError>::custom("ser err");
            assert!(format!("{ser_custom}").contains("ser err"));
        }

        let relocated = Error::new(
            ErrorKind::UnexpectedQuote,
            Location {
                byte: 5,
                line: 2,
                record: 1,
                field: 0,
            },
        );
        #[cfg(any(test, feature = "std"))]
        let relocated = {
            let mut relocated = relocated;
            relocated.relocate(10, 3, 2);
            assert_eq!(relocated.location().byte, 15);
            assert_eq!(relocated.location().line, 4);
            assert_eq!(relocated.location().record, 2);
            relocated
        };

        let relocated_at = relocated.at(Location {
            byte: 100,
            line: 10,
            record: 5,
            field: 0,
        });
        assert_eq!(relocated_at.location().byte, 100);
    }

    #[test]
    fn debug_labels_and_equality_components_are_exact() {
        let error = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN);
        let rendered = format!("{error:?}");
        assert!(rendered.starts_with("Error {"), "{rendered}");
        assert!(rendered.contains("kind: InvalidValue"), "{rendered}");
        assert!(rendered.contains("location: Location"), "{rendered}");
        assert!(rendered.contains("source: None"), "{rendered}");

        let different_kind = Error::new(ErrorKind::EmptyField, Location::UNKNOWN);
        assert_ne!(error, different_kind);
        let different_location = Error::new(
            ErrorKind::InvalidValue,
            Location {
                byte: 1,
                ..Location::UNKNOWN
            },
        );
        assert_ne!(error, different_location);

        let detailed = Error::detailed(ErrorKind::InvalidValue, "detail");
        assert_eq!(error, detailed);
    }

    #[test]
    fn display_escapes_control_characters_in_input_text() {
        let error = Error::detailed(ErrorKind::Serde, "unknown variant `a\r\n\x1b[2J`").with_field_name("na\nme\x1b[31m\u{202e}\u{2066}");
        assert_eq!(
            error.to_string(),
            "field na\\nme\\u{1b}[31m\\u{202e}\\u{2066}: unknown variant `a\\r\\n\\u{1b}[2J`"
        );
        assert_eq!(error.field_name(), Some("na\nme\x1b[31m\u{202e}\u{2066}"));

        let printable = Error::detailed(ErrorKind::Serde, "say \"hi\" \\ caf\u{e9}").with_field_name("e\u{301}t\u{e9} \"q\"");
        assert_eq!(printable.to_string(), "field e\u{301}t\u{e9} \"q\": say \"hi\" \\ caf\u{e9}");
    }

    #[cfg(any(test, feature = "std"))]
    #[test]
    #[cfg_attr(
        miri,
        ignore = "native backtrace formatting reads the working directory; native and cargo careful suites cover it"
    )]
    fn display_appends_only_a_captured_backtrace() {
        let mut error = Error::detailed(ErrorKind::Decode, "summary");
        error.0.backtrace = Backtrace::disabled();
        assert_eq!(error.to_string(), "summary");

        error.0.backtrace = Backtrace::force_capture();
        assert_eq!(error.backtrace().status(), BacktraceStatus::Captured);
        let shown = error.to_string();
        assert!(shown.starts_with("summary\n\nStack backtrace:\n"), "{shown}");
    }
}
