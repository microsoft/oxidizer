// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::borrow::Cow;
#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::any::{self, Any};
use core::error::Error as StdError;
use core::{fmt, result, str};
#[cfg(any(test, feature = "std"))]
use std::backtrace::Backtrace;
#[cfg(any(any(test, feature = "std"), test))]
use std::borrow::Cow;
#[cfg(any(test, feature = "std"))]
use std::io;

#[cfg(any(test, feature = "serde"))]
use serde::de;
#[cfg(any(test, feature = "serde"))]
use serde::ser;

use crate::{ErrorKind, Location};
#[derive(Clone)]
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
    /// Human-readable detail paired with an underlying typed cause.
    #[cfg(any(test, feature = "serde"))]
    DetailedCause {
        detail: Cow<'static, str>,
        cause: Arc<dyn StdError + Send + Sync>,
    },
}

const MAX_DEBUG_SOURCE_BYTES: usize = 256;
const TRUNCATED_SUFFIX: &str = "... (truncated)";

struct BoundedDebug<'a, T: ?Sized>(&'a T);

impl<T: fmt::Debug + ?Sized> fmt::Debug for BoundedDebug<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct BoundedWriter<'a, 'b> {
            inner: &'a mut fmt::Formatter<'b>,
            remaining: usize,
            truncated: bool,
        }

        impl fmt::Write for BoundedWriter<'_, '_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if self.truncated {
                    return Ok(());
                }
                if s.len() <= self.remaining {
                    self.remaining -= s.len();
                    return self.inner.write_str(s);
                }
                let cutoff = s.floor_char_boundary(self.remaining);
                self.remaining = 0;
                self.truncated = true;
                self.inner.write_str(&s[..cutoff])?;
                self.inner.write_str(TRUNCATED_SUFFIX)
            }
        }

        let mut writer = BoundedWriter {
            inner: f,
            remaining: MAX_DEBUG_SOURCE_BYTES,
            truncated: false,
        };
        fmt::Write::write_fmt(&mut writer, format_args!("{:?}", self.0))
    }
}

impl fmt::Debug for ErrorSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            #[cfg(any(test, feature = "std"))]
            Self::Io(error) => f.debug_tuple("Io").field(&BoundedDebug(error.as_ref())).finish(),
            Self::Detail(detail) => f.debug_tuple("Detail").field(&BoundedDebug(detail.as_ref())).finish(),
            Self::Custom(error) => f.debug_tuple("Custom").field(&BoundedDebug(error.as_ref())).finish(),
            #[cfg(any(test, feature = "serde"))]
            Self::DetailedCause { detail, cause } => f
                .debug_struct("DetailedCause")
                .field("detail", &BoundedDebug(detail.as_ref()))
                .field("cause", &BoundedDebug(cause.as_ref()))
                .finish(),
        }
    }
}

/// The error type for every fallible operation in this crate.
///
/// An error reports what failed through [`kind`](Self::kind) and, when a CSV
/// source position is available, where it failed through
/// [`location`](Self::location): byte offset, line, record, and field. Not
/// every error has a CSV source position (for example, configuration or direct
/// field-conversion errors); check [`Location::is_known`] before treating the
/// location as a document position. When a typed decode fails,
/// [`field_name`](Self::field_name) also names the target field.
///
/// Match on [`ErrorKind`] when your code reacts to the failure category.
/// Use [`Display`](core::fmt::Display), which includes the position when known,
/// when you only report the error.
///
/// `Display` describes this error alone.
/// When another error caused it (such as `std::io::Error` or a field conversion error), [`source`](core::error::Error::source) returns that cause instead of repeating it in the message.
/// A reporter that walks the error chain therefore prints the cause once.
/// Text taken from the input, such as a header name, prints with control characters escaped so a crafted header cannot forge a log line.
///
/// With the `std` feature, an error can also capture a call stack.
/// As with `std::backtrace::Backtrace::capture`, capture stays off unless `RUST_LIB_BACKTRACE` or `RUST_BACKTRACE` enables it.
#[cfg_attr(
    any(test, feature = "std"),
    doc = "`Display` omits the trace; inspect it through [`Error::backtrace`]."
)]
#[cfg_attr(not(any(test, feature = "std")), doc = "`Error::backtrace` requires the `std` feature.")]
/// Clones created through [`Clone`] do not retain a captured backtrace and expose a disabled backtrace instead.
///
/// Because an error can retain an arbitrary caller-provided cause, `Error` does not implement [`core::panic::UnwindSafe`] or [`core::panic::RefUnwindSafe`].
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
pub struct Error(Option<Box<ErrorRepr>>);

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
    #[inline]
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[expect(clippy::panic, reason = "speculative window errors are discarded before escaping engine probes")]
    const fn repr(&self) -> &ErrorRepr {
        match &self.0 {
            Some(repr) => repr,
            None => panic!("speculative streaming-window error escaped its window probe"),
        }
    }

    #[inline]
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[expect(clippy::panic, reason = "speculative window errors are discarded before escaping engine probes")]
    fn repr_mut(&mut self) -> &mut ErrorRepr {
        match self.0.as_deref_mut() {
            Some(repr) => repr,
            None => panic!("speculative streaming-window error escaped its window probe"),
        }
    }

    #[cfg(any(test, feature = "std", feature = "index"))]
    #[inline]
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[expect(clippy::panic, reason = "speculative window errors are discarded before escaping engine probes")]
    fn into_repr(self) -> Box<ErrorRepr> {
        match self.0 {
            Some(repr) => repr,
            None => panic!("speculative streaming-window error escaped its window probe"),
        }
    }

    // Kept out of line so that capturing the backtrace stays off the paths
    // that only might fail.
    #[cold]
    #[inline(never)]
    fn from_parts(kind: ErrorKind, location: Location, source: ErrorSource) -> Self {
        Self(Some(Box::new(ErrorRepr {
            kind,
            location,
            field_name: None,
            source,
            #[cfg(any(test, feature = "std"))]
            backtrace: Backtrace::capture(),
        })))
    }

    /// Build a zero-allocation speculative streaming-window error.
    ///
    /// Used for tentative window probes that hit an unterminated quoted field
    /// and are discarded by the enclosing `Engine::speculate` caller before
    /// returning to user code.
    #[inline]
    pub(crate) const fn speculative_unterminated() -> Self {
        Self(None)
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
        error.repr_mut().field_name = name.map(Cow::Borrowed);
        error
    }

    /// Name the target field this error is about.
    #[must_use]
    pub(crate) fn with_field_name(mut self, name: impl Into<Cow<'static, str>>) -> Self {
        self.repr_mut().field_name = Some(name.into());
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

    #[cfg(any(test, feature = "index", feature = "parallel"))]
    #[cold]
    #[inline(never)]
    pub(crate) fn from_source<E>(kind: ErrorKind, error: E) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        Self::from_parts(kind, Location::UNKNOWN, ErrorSource::Custom(Arc::new(error)))
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn serde_source<E>(detail: impl Into<Cow<'static, str>>, error: E) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        Self::from_parts(
            ErrorKind::Serde,
            Location::UNKNOWN,
            ErrorSource::DetailedCause {
                detail: detail.into(),
                cause: Arc::new(error),
            },
        )
    }

    #[cfg(any(test, feature = "std"))]
    pub(crate) fn io(error: io::Error, location: Location) -> Self {
        Self::from_parts(ErrorKind::Io(error.kind()), location, ErrorSource::Io(Arc::new(error)))
    }

    #[cfg(any(test, feature = "std"))]
    pub(crate) fn io_at_start(error: io::Error) -> Self {
        Self::io(error, Location::START)
    }

    pub(crate) fn utf8(error: str::Utf8Error, index: usize, mut location: Location) -> Self {
        location.field = index;
        Self::from_parts(ErrorKind::InvalidUtf8(error), location, ErrorSource::None)
    }

    /// Adopt an arbitrary [`crate::FromBytes`] failure at `location`.
    ///
    /// A conversion that reports a [`FromBytesError`](crate::FromBytesError) or [`ErrorKind`] keeps its category without allocating.
    /// Any other error belongs to the target type, so this method keeps it as the source and classifies the error as [`ErrorKind::InvalidValue`].
    pub(crate) fn from_conversion<E>(error: E, mut location: Location, index: usize) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        location.field = index;
        if let Some(&err) = <dyn Any>::downcast_ref::<crate::FromBytesError>(&error) {
            Self::from_parts(ErrorKind::from(err), location, ErrorSource::None)
        } else if let Some(&kind) = <dyn Any>::downcast_ref::<ErrorKind>(&error) {
            Self::from_parts(kind, location, ErrorSource::None)
        } else {
            Self::from_parts(ErrorKind::InvalidValue, location, ErrorSource::Custom(Arc::new(error)))
        }
    }

    /// Adopt a `parse_with` conversion failure from generated decode code.
    ///
    /// `#[derive(CsvDecode)]` generates calls to this constructor for `#[csv(parse_with = "...")]` fields.
    /// It preserves an [`ErrorKind`] as the error category; otherwise it classifies the failure as [`ErrorKind::InvalidValue`] while retaining the original cause in the error chain, and records the field index and static name.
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

    /// Build an encode-policy error for a rejected field from a custom
    /// [`EncodeVisitor`](crate::encoding::EncodeVisitor).
    ///
    /// Classifies the failure as [`ErrorKind::Encode`], records `field_index`
    /// and the optional `field_name`, and preserves `source` in the error
    /// chain. Available in `no_std` + `alloc` builds.
    ///
    /// ```
    /// use coseva::{Error, ErrorKind};
    ///
    /// #[derive(Debug)]
    /// struct DisallowedValue;
    /// impl core::fmt::Display for DisallowedValue {
    ///     fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
    ///         f.write_str("formula prefix is not allowed")
    ///     }
    /// }
    /// impl core::error::Error for DisallowedValue {}
    ///
    /// let error = Error::encode_field(1, Some("notes"), DisallowedValue);
    /// assert_eq!(error.kind(), ErrorKind::Encode);
    /// assert_eq!(error.location().field, 1);
    /// assert_eq!(error.field_name(), Some("notes"));
    /// assert!(core::error::Error::source(&error).is_some());
    /// ```
    #[must_use]
    #[cold]
    #[inline(never)]
    pub fn encode_field<E>(field_index: usize, field_name: Option<&'static str>, source: E) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        let mut error = Self::from_parts(
            ErrorKind::Encode,
            Location {
                field: field_index,
                ..Location::UNKNOWN
            },
            ErrorSource::Custom(Arc::new(source)),
        );
        error.repr_mut().field_name = field_name.map(Cow::Borrowed);
        error
    }

    /// Record the field index for this error and leave the rest of the location unknown.
    ///
    /// Serde reports positional field failures before a parser supplies the byte and line position of the record.
    /// [`Self::at`] fills in those fields later while keeping this index.
    #[must_use]
    pub(crate) fn with_field_index(mut self, index: usize) -> Self {
        self.repr_mut().location.field = index;
        self
    }

    /// Give a field-only error the position of the record carrying it.
    ///
    /// This keeps the field index from the conversion and copies every other field from `location`.
    pub(crate) fn at(mut self, location: Location) -> Self {
        let repr = self.repr_mut();
        let field = repr.location.field;
        repr.location = Location { field, ..location };
        self
    }

    #[cfg(any(test, feature = "std"))]
    #[cfg(test)]
    fn relocate(&mut self, byte_offset: usize, line: u64, record: u64) {
        let location = &mut self.repr_mut().location;
        location.byte = location.byte.saturating_add(byte_offset);
        location.line = location.line.saturating_add(line.saturating_sub(1));
        location.record = record;
    }

    pub(crate) fn rebase_stream_window(&mut self, byte_offset: usize) {
        let location = &mut self.repr_mut().location;
        location.byte = location.byte.saturating_add(byte_offset);
    }

    /// Error category.
    ///
    /// Prefer the high-level category predicates
    /// ([`is_utf8`](Self::is_utf8), [`is_syntax`](Self::is_syntax),
    /// [`is_limit`](Self::is_limit), [`is_decode`](Self::is_decode),
    /// [`is_encode`](Self::is_encode), [`is_index`](Self::is_index),
    /// [`is_configuration`](Self::is_configuration), and
    /// [`is_cancelled`](Self::is_cancelled)) unless your code needs to react
    /// to a specific [`ErrorKind`] variant or payload.
    #[cfg_attr(any(test, feature = "std"), doc = "The `std` feature also provides [`is_io`](Self::is_io).")]
    #[cfg_attr(not(any(test, feature = "std")), doc = "The `is_io` predicate requires the `std` feature.")]
    #[must_use]
    #[inline]
    pub const fn kind(&self) -> ErrorKind {
        match &self.0 {
            Some(repr) => repr.kind,
            None => ErrorKind::UnterminatedQuotedField,
        }
    }

    /// Whether an input or output operation failed.
    #[cfg(any(test, feature = "std"))]
    #[must_use]
    #[inline]
    pub const fn is_io(&self) -> bool {
        matches!(self.kind(), ErrorKind::Io(_))
    }

    /// Whether a text operation encountered invalid UTF-8.
    #[must_use]
    #[inline]
    pub const fn is_utf8(&self) -> bool {
        matches!(self.kind(), ErrorKind::InvalidUtf8(_))
    }

    /// Whether parser or emitter configuration was rejected.
    #[must_use]
    #[inline]
    pub const fn is_configuration(&self) -> bool {
        matches!(self.kind(), ErrorKind::Configuration)
    }

    /// Whether the session was canceled after an undrained operation was dropped.
    #[must_use]
    #[inline]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.kind(), ErrorKind::Cancelled)
    }

    /// Whether CSV framing, escaping, a required record ending, or input-boundary policy failed.
    ///
    /// In addition to malformed quotes, escapes, and record endings, this
    /// matches a leading UTF-8 BOM rejected by policy ([`ErrorKind::RejectedBom`])
    /// and an incomplete append boundary ([`ErrorKind::UnterminatedRecord`]).
    /// Resource limits, field counts, and value conversions are not syntax errors.
    #[must_use]
    #[inline]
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

    /// Whether a configured resource limit or representable location bound was exceeded.
    #[must_use]
    #[inline]
    pub const fn is_limit(&self) -> bool {
        matches!(
            self.kind(),
            ErrorKind::RecordTooLarge { .. }
                | ErrorKind::FieldTooLarge { .. }
                | ErrorKind::TooManyFields { .. }
                | ErrorKind::LocationOverflow
        )
    }

    /// Whether typed decoding, field conversion, header matching, or field-count validation failed.
    #[must_use]
    #[inline]
    pub const fn is_decode(&self) -> bool {
        matches!(
            self.kind(),
            ErrorKind::EmptyField
                | ErrorKind::InvalidDigit
                | ErrorKind::OutOfRange
                | ErrorKind::InvalidValue
                | ErrorKind::MissingHeader
                | ErrorKind::DuplicateHeader
                | ErrorKind::Decode
                | ErrorKind::Serde
                | ErrorKind::FieldCountMismatch { .. }
        )
    }

    /// Whether a record could not be encoded under the configured policy.
    #[must_use]
    #[inline]
    pub const fn is_encode(&self) -> bool {
        matches!(self.kind(), ErrorKind::Encode)
    }

    /// Whether a persistent index lookup or validation failed.
    #[must_use]
    #[inline]
    pub const fn is_index(&self) -> bool {
        matches!(
            self.kind(),
            ErrorKind::SourceMismatch | ErrorKind::RecordOutOfRange { .. } | ErrorKind::InvalidIndex
        )
    }

    /// Error location.
    ///
    /// Check [`Location::is_known`] to determine whether the error came from a
    /// CSV source position; an unknown source position may still carry context
    /// such as a field index.
    #[must_use]
    #[inline]
    pub const fn location(&self) -> Location {
        self.repr().location
    }

    /// Typed target field name, when available.
    #[must_use]
    pub fn field_name(&self) -> Option<&str> {
        match &self.repr().field_name {
            Some(name) => Some(name.as_ref()),
            None => None,
        }
    }

    /// Borrow the underlying I/O error, if this was an I/O failure.
    ///
    /// Unlike [`Self::into_io_error`], borrowing always returns the original
    /// [`io::Error`] — preserving [`io::Error::raw_os_error`] and custom
    /// inner payloads even when other clones of this `Error` are alive.
    #[must_use]
    #[cfg(any(test, feature = "std"))]
    pub fn io_error(&self) -> Option<&io::Error> {
        match &self.repr().source {
            ErrorSource::Io(error) => Some(error.as_ref()),
            ErrorSource::None | ErrorSource::Custom(_) | ErrorSource::Detail(_) => None,
            #[cfg(any(test, feature = "serde"))]
            ErrorSource::DetailedCause { .. } => None,
        }
    }

    /// Recover the underlying I/O error, if this was an I/O failure.
    ///
    /// When no other clone of this error is alive, returns the original
    /// [`io::Error`]. When another clone still shares it, returns a new
    /// [`io::Error`] preserving [`io::Error::raw_os_error`] when present, or
    /// the same [`io::ErrorKind`] and formatted message otherwise (dropping any
    /// custom inner payload). To inspect the original error without moving or
    /// reconstructing it, use [`Self::io_error`] or
    /// [`core::error::Error::source`].
    #[must_use]
    #[cfg(any(test, feature = "std"))]
    pub fn into_io_error(self) -> Option<io::Error> {
        match self.into_repr().source {
            ErrorSource::Io(error) => Some(Arc::try_unwrap(error).unwrap_or_else(|shared| {
                shared.raw_os_error().map_or_else(
                    || io::Error::new(shared.kind(), alloc::format!("{shared}")),
                    io::Error::from_raw_os_error,
                )
            })),
            ErrorSource::None | ErrorSource::Custom(_) | ErrorSource::Detail(_) => None,
            #[cfg(any(test, feature = "serde"))]
            ErrorSource::DetailedCause { .. } => None,
        }
    }

    #[cfg(any(test, feature = "index"))]
    #[cold]
    #[inline(never)]
    pub(crate) fn map_io(self, wrap: impl FnOnce(io::Error) -> io::Error) -> Self {
        let repr = self.into_repr();
        let location = repr.location;
        match repr.source {
            ErrorSource::Io(error) => {
                let inner = Arc::try_unwrap(error).unwrap_or_else(|shared| io::Error::new(shared.kind(), alloc::format!("{shared}")));
                Self::io(wrap(inner), location)
            }
            ErrorSource::None | ErrorSource::Custom(_) | ErrorSource::Detail(_) => Self(Some(repr)),
            #[cfg(any(test, feature = "serde"))]
            ErrorSource::DetailedCause { .. } => Self(Some(repr)),
        }
    }

    /// The call stack at the point this error was raised.
    ///
    /// Captured as [`Backtrace::capture`] does, so its
    /// [`status`](Backtrace::status) is
    /// [`std::backtrace::BacktraceStatus::Disabled`] unless
    /// `RUST_LIB_BACKTRACE` or `RUST_BACKTRACE` asks for traces. Clones
    /// created through [`Clone`] do not retain a captured backtrace and report
    /// [`std::backtrace::BacktraceStatus::Disabled`].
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
    ///     assert!(!error.backtrace().to_string().is_empty());
    /// }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    #[must_use = "this only borrows the backtrace the error captured"]
    #[cfg(any(test, feature = "std"))]
    pub fn backtrace(&self) -> &Backtrace {
        &self.repr().backtrace
    }
}

impl Clone for Error {
    fn clone(&self) -> Self {
        let repr = self.repr();
        Self(Some(Box::new(ErrorRepr {
            kind: repr.kind,
            location: repr.location,
            field_name: repr.field_name.clone(),
            source: repr.source.clone(),
            #[cfg(any(test, feature = "std"))]
            backtrace: Backtrace::disabled(),
        })))
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Flattened, so boxing the payload does not show up in output.
        let repr = self.repr();
        let name = any::type_name::<Self>()
            .rsplit("::")
            .next()
            .expect("rsplit on a string slice always yields at least one segment");
        f.debug_struct(name)
            .field("kind", &repr.kind)
            .field("location", &repr.location)
            .field("source", &repr.source)
            .finish()
    }
}

impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        let left = self.repr();
        let right = other.repr();
        left.kind == right.kind && left.location == right.location
    }
}

impl Eq for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let repr = self.repr();
        if repr.location.is_known() {
            write!(f, "CSV error at {}: ", repr.location)?;
        }
        if let Some(name) = &repr.field_name {
            write!(f, "field {}: ", Escaped(name))?;
        }
        // An `Io` or `Custom` cause is reported through `source`, so only the
        // kind summarizes it here.
        match &repr.source {
            ErrorSource::Detail(detail) => write!(f, "{}", Escaped(detail))?,
            #[cfg(any(test, feature = "serde"))]
            ErrorSource::DetailedCause { detail, .. } => write!(f, "{}", Escaped(detail))?,
            _ => write!(f, "{}", repr.kind)?,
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
        match &self.repr().source {
            ErrorSource::None => None,
            #[cfg(any(test, feature = "std"))]
            ErrorSource::Io(error) => Some(error.as_ref()),
            ErrorSource::Detail(_) => None,
            ErrorSource::Custom(error) => Some(error.as_ref()),
            #[cfg(any(test, feature = "serde"))]
            ErrorSource::DetailedCause { cause, .. } => Some(cause.as_ref()),
        }
    }
}

/// Convert a location-less I/O error into an [`Error`].
///
/// Adopts an I/O error with no position in a CSV source, such as one on an index file or output sink, so `?` can propagate it.
///
/// The resulting error has [`kind`](Error::kind) set to [`ErrorKind::Io`] with the same I/O kind and [`location`](Error::location) set to [`Location::UNKNOWN`].
/// The original I/O error stays in [`source`](core::error::Error::source), [`io_error`](Error::io_error) borrows it directly, and [`into_io_error`](Error::into_io_error) returns it when no other clone is alive (or reconstructs it from its raw OS error code when present, or its kind and message otherwise).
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
    use core::fmt::Write as _;
    #[cfg(any(test, feature = "std"))]
    use std::backtrace::BacktraceStatus;
    use std::error;

    #[cfg(any(test, feature = "serde"))]
    use serde::de::Error as DeError;
    #[cfg(any(test, feature = "serde"))]
    use serde::ser::Error as SerError;

    use super::*;

    fn without_backtrace(mut error: Error) -> Error {
        error.repr_mut().backtrace = Backtrace::disabled();
        error
    }

    #[test]
    fn display_propagates_sink_failures_in_plain_and_escaped_output() {
        struct Refusing<'a>(&'a str);
        impl fmt::Write for Refusing<'_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if s.contains(self.0) { Err(fmt::Error) } else { Ok(()) }
            }
        }

        let detailed = without_backtrace(Error::detailed(ErrorKind::Decode, "plain\nmessage"));
        assert_eq!(write!(Refusing("plain"), "{detailed}"), Err(fmt::Error));
        assert_eq!(write!(Refusing("\\"), "{detailed}"), Err(fmt::Error));
        let plain = without_backtrace(Error::new(ErrorKind::ParserFailed, Location::UNKNOWN));
        assert_eq!(write!(Refusing("parser stopped"), "{plain}"), Err(fmt::Error));
        assert_eq!(plain.to_string(), "parser stopped after an earlier error");
    }

    #[test]
    fn conversion_and_field_metadata_constructors_preserve_kind_and_field_info() {
        let from_kind = Error::from_conversion(ErrorKind::InvalidValue, Location::UNKNOWN, 1);
        assert_eq!(from_kind.kind(), ErrorKind::InvalidValue);
        assert_eq!(from_kind.location().field, 1);
        assert!(error::Error::source(&from_kind).is_none());

        let field_named = Error::field(ErrorKind::InvalidValue, 2, Some("f1"));
        assert_eq!(field_named.field_name(), Some("f1"));
        let field_unnamed = Error::field(ErrorKind::InvalidValue, 2, None);
        assert_eq!(field_unnamed.field_name(), None);

        let named_borrowed = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN).with_field_name("my_field");
        assert_eq!(named_borrowed.field_name(), Some("my_field"));
        let named_owned = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN).with_field_name(String::from("owned_field"));
        assert_eq!(named_owned.field_name(), Some("owned_field"));

        let field_conv = Error::from_field_conversion(io::Error::other("custom"), 2, "my_field");
        assert_eq!(field_conv.kind(), ErrorKind::InvalidValue);
        assert_eq!(field_conv.location().field, 2);
        assert_eq!(field_conv.field_name(), Some("my_field"));
        assert!(error::Error::source(&field_conv).is_some());

        #[expect(invalid_from_utf8, reason = "test intentionally constructs a Utf8Error from invalid UTF-8 bytes")]
        let utf8_err = str::from_utf8(&[0xff_u8]).expect_err("0xff is invalid UTF-8");
        let err_utf8 = Error::utf8(utf8_err, 1, Location::UNKNOWN);
        assert!(err_utf8.is_utf8());
        assert_eq!(err_utf8.location().field, 1);
    }

    #[test]
    fn io_error_preserves_source_and_extracts_underlying_error() {
        #[derive(Debug)]
        struct CustomIoPayload(u32);
        impl fmt::Display for CustomIoPayload {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "payload {}", self.0)
            }
        }
        impl error::Error for CustomIoPayload {}

        let io_err = without_backtrace(Error::io_at_start(io::Error::new(io::ErrorKind::NotFound, "cities.csv is gone")));
        assert_eq!(io_err.location(), Location::START);
        let shown = format!("{io_err}");
        assert!(shown.ends_with(": input or output failed: entity not found"), "{shown}");
        let cause = error::Error::source(&io_err).map(ToString::to_string);
        assert_eq!(cause.as_deref(), Some("cities.csv is gone"));
        let extracted = io_err.into_io_error().expect("I/O error extracts");
        assert_eq!(extracted.kind(), io::ErrorKind::NotFound);

        let shared = Error::io(io::Error::new(io::ErrorKind::NotFound, "not found"), Location::UNKNOWN);
        assert!(error::Error::source(&shared).is_some());
        let cloned = shared.clone();
        assert_eq!(cloned.backtrace().status(), BacktraceStatus::Disabled);
        assert_eq!(cloned.io_error().map(io::Error::kind), Some(io::ErrorKind::NotFound));
        assert_eq!(cloned.io_error().map(ToString::to_string).as_deref(), Some("not found"));
        let reconstructed = shared.into_io_error().expect("shared I/O error reconstructs");
        assert_eq!(reconstructed.kind(), io::ErrorKind::NotFound);
        assert_eq!(reconstructed.to_string(), "not found");
        assert_eq!(cloned.kind(), ErrorKind::Io(io::ErrorKind::NotFound));

        let raw_os = Error::from(io::Error::from_raw_os_error(2));
        let raw_os_clone = raw_os.clone();
        assert_eq!(raw_os.io_error().and_then(io::Error::raw_os_error), Some(2));
        assert_eq!(raw_os_clone.io_error().and_then(io::Error::raw_os_error), Some(2));

        let custom_payload = Error::from(io::Error::other(CustomIoPayload(77)));
        let custom_clone = custom_payload.clone();
        let borrowed = custom_clone
            .io_error()
            .expect("borrowing accessor preserves custom payload on clones");
        assert_eq!(
            borrowed
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<CustomIoPayload>())
                .map(|payload| payload.0),
            Some(77)
        );
        drop(custom_payload);

        let detailed = Error::detailed(ErrorKind::Serde, "detailed error");
        assert!(detailed.io_error().is_none());
        assert!(detailed.into_io_error().is_none());
        #[cfg(any(test, feature = "serde"))]
        {
            let serde_cause = Error::serde_source("bad field", CustomIoPayload(1));
            assert!(serde_cause.io_error().is_none());
        }
    }

    #[test]
    fn category_predicates_and_encode_field_constructor_classify_errors() {
        #[derive(Debug)]
        struct Rejected;
        impl fmt::Display for Rejected {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("rejected")
            }
        }
        impl error::Error for Rejected {}

        let encode_err = Error::encode_field(3, Some("formula"), Rejected);
        assert_eq!(encode_err.kind(), ErrorKind::Encode);
        assert!(encode_err.is_encode());
        assert!(!encode_err.is_limit());
        assert!(!encode_err.is_decode());
        assert!(!encode_err.is_index());
        assert_eq!(encode_err.location().field, 3);
        assert_eq!(encode_err.field_name(), Some("formula"));
        assert!(error::Error::source(&encode_err).is_some());

        let unnamed_encode = Error::encode_field(0, None, Rejected);
        assert!(unnamed_encode.is_encode());
        assert_eq!(unnamed_encode.field_name(), None);

        assert!(Error::new(ErrorKind::RecordTooLarge { limit: 8 }, Location::UNKNOWN).is_limit());
        assert!(Error::new(ErrorKind::FieldTooLarge { limit: 4 }, Location::UNKNOWN).is_limit());
        assert!(Error::new(ErrorKind::TooManyFields { limit: 2 }, Location::UNKNOWN).is_limit());
        assert!(Error::new(ErrorKind::LocationOverflow, Location::UNKNOWN).is_limit());

        assert!(Error::new(ErrorKind::EmptyField, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::InvalidDigit, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::OutOfRange, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::InvalidValue, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::MissingHeader, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::DuplicateHeader, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::Decode, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::Serde, Location::UNKNOWN).is_decode());
        assert!(Error::new(ErrorKind::FieldCountMismatch { expected: 2, actual: 1 }, Location::UNKNOWN).is_decode());

        assert!(Error::new(ErrorKind::SourceMismatch, Location::UNKNOWN).is_index());
        assert!(Error::new(ErrorKind::RecordOutOfRange { record: 5 }, Location::UNKNOWN).is_index());
        assert!(Error::new(ErrorKind::InvalidIndex, Location::UNKNOWN).is_index());
    }

    #[test]
    fn display_and_source_handle_plain_custom_and_detailed_errors() {
        let plain = without_backtrace(Error::new(ErrorKind::InvalidValue, Location::UNKNOWN));
        let same = without_backtrace(Error::new(ErrorKind::InvalidValue, Location::UNKNOWN));
        assert_eq!(plain, same);
        assert!(error::Error::source(&plain).is_none());
        assert!(!plain.to_string().is_empty());

        let named = without_backtrace(Error::new(ErrorKind::InvalidValue, Location::UNKNOWN).with_field_name("my_field"));
        assert!(named.to_string().starts_with("field my_field: "));

        let custom = without_backtrace(Error::from_conversion(io::Error::other("custom"), Location::UNKNOWN, 0));
        assert!(error::Error::source(&custom).is_some());
        assert!(!custom.to_string().contains("custom"));

        let detailed = without_backtrace(Error::detailed(ErrorKind::Serde, "detailed error"));
        assert!(error::Error::source(&detailed).is_none());
        assert!(detailed.to_string().contains("detailed error"));
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn serde_error_constructors_record_field_and_message() {
        let indexed = Error::new(ErrorKind::Serde, Location::UNKNOWN).with_field_index(3);
        assert_eq!(indexed.location().field, 3);

        let missing = Error::missing_field("foo");
        assert_eq!(missing.field_name(), Some("foo"));

        let unknown = without_backtrace(Error::unknown_field("bar", &["foo"]));
        assert!(unknown.to_string().contains("unknown field `bar`"));

        let de_custom_args = without_backtrace(<Error as DeError>::custom(format_args!("de err {}", 123)));
        assert!(de_custom_args.to_string().contains("de err 123"));

        let de_custom_str = without_backtrace(<Error as DeError>::custom("de err str"));
        assert!(de_custom_str.to_string().contains("de err str"));

        let ser_custom = without_backtrace(<Error as SerError>::custom("ser err"));
        assert!(ser_custom.to_string().contains("ser err"));
    }

    #[test]
    fn relocate_and_at_update_error_locations() {
        let mut relocated = Error::new(
            ErrorKind::UnexpectedQuote,
            Location {
                byte: 5,
                line: 2,
                record: 1,
                field: 0,
            },
        );
        relocated.relocate(10, 3, 2);
        assert_eq!(relocated.location().byte, 15);
        assert_eq!(relocated.location().line, 4);
        assert_eq!(relocated.location().record, 2);

        let relocated_at = relocated.at(Location {
            byte: 100,
            line: 10,
            record: 5,
            field: 0,
        });
        assert_eq!(relocated_at.location().byte, 100);
        assert_eq!(relocated_at.location().line, 10);
        assert_eq!(relocated_at.location().record, 5);
    }

    #[test]
    fn debug_formats_error() {
        struct FailAfter(usize);
        impl fmt::Write for FailAfter {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if s.len() > self.0 {
                    return Err(fmt::Error);
                }
                self.0 -= s.len();
                Ok(())
            }
        }

        let error = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN);
        let rendered = format!("{error:?}");
        assert!(rendered.contains("source: None"), "{rendered}");

        let short_detail = Error::detailed(ErrorKind::Decode, "short readable message");
        let short_rendered = format!("{short_detail:?}");
        assert!(short_rendered.contains("short readable message"), "{short_rendered}");
        assert!(!short_rendered.contains(TRUNCATED_SUFFIX), "{short_rendered}");

        let long_detail = Error::detailed(ErrorKind::Decode, format!("{}TAIL_CANARY", "a".repeat(600)));
        let long_rendered = format!("{long_detail:?}");
        assert!(long_rendered.contains(TRUNCATED_SUFFIX), "{long_rendered}");
        assert!(!long_rendered.contains("TAIL_CANARY"), "{long_rendered}");
        assert!(long_rendered.len() < 400, "{long_rendered}");

        let utf8_detail = Error::detailed(ErrorKind::Decode, format!("{}UTF8_TAIL", "é".repeat(200)));
        let utf8_rendered = format!("{utf8_detail:?}");
        assert!(utf8_rendered.contains(TRUNCATED_SUFFIX), "{utf8_rendered}");
        assert!(!utf8_rendered.contains("UTF8_TAIL"), "{utf8_rendered}");
        assert!(utf8_rendered.len() < 400, "{utf8_rendered}");

        let short_io = Error::io(io::Error::other("short io cause"), Location::UNKNOWN);
        let short_io_rendered = format!("{short_io:?}");
        assert!(short_io_rendered.contains("short io cause"), "{short_io_rendered}");
        assert!(!short_io_rendered.contains(TRUNCATED_SUFFIX), "{short_io_rendered}");

        let long_io = Error::io(io::Error::other(format!("{}IO_TAIL", "b".repeat(600))), Location::UNKNOWN);
        let long_io_rendered = format!("{long_io:?}");
        assert!(long_io_rendered.contains(TRUNCATED_SUFFIX), "{long_io_rendered}");
        assert!(!long_io_rendered.contains("IO_TAIL"), "{long_io_rendered}");
        assert!(long_io_rendered.len() < 400, "{long_io_rendered}");

        let long_custom = Error::from_conversion(io::Error::other(format!("{}CUSTOM_TAIL", "c".repeat(600))), Location::UNKNOWN, 0);
        let long_custom_rendered = format!("{long_custom:?}");
        assert!(long_custom_rendered.contains("Custom("), "{long_custom_rendered}");
        assert!(long_custom_rendered.contains(TRUNCATED_SUFFIX), "{long_custom_rendered}");
        assert!(!long_custom_rendered.contains("CUSTOM_TAIL"), "{long_custom_rendered}");
        assert!(long_custom_rendered.len() < 400, "{long_custom_rendered}");

        assert_eq!(write!(FailAfter(128), "{long_detail:?}"), Err(fmt::Error));
    }

    #[test]
    fn equality_compares_kind_and_location() {
        let error = Error::new(ErrorKind::InvalidValue, Location::UNKNOWN);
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
        let error = without_backtrace(
            Error::detailed(ErrorKind::Serde, "unknown variant `a\r\n\x1b[2J`").with_field_name("na\nme\x1b[31m\u{202e}\u{2066}"),
        );
        assert_eq!(
            error.to_string(),
            "field na\\nme\\u{1b}[31m\\u{202e}\\u{2066}: unknown variant `a\\r\\n\\u{1b}[2J`"
        );
        assert_eq!(error.field_name(), Some("na\nme\x1b[31m\u{202e}\u{2066}"));

        let printable =
            without_backtrace(Error::detailed(ErrorKind::Serde, "say \"hi\" \\ caf\u{e9}").with_field_name("e\u{301}t\u{e9} \"q\""));
        assert_eq!(printable.to_string(), "field e\u{301}t\u{e9} \"q\": say \"hi\" \\ caf\u{e9}");
    }

    #[cfg(any(test, feature = "std"))]
    #[test]
    #[cfg_attr(
        miri,
        ignore = "native backtrace formatting reads the working directory; native and cargo careful suites cover it"
    )]
    fn display_omits_captured_backtrace_while_preserving_accessor() {
        let mut error = Error::detailed(ErrorKind::Decode, "summary");
        error.repr_mut().backtrace = Backtrace::disabled();
        assert_eq!(error.to_string(), "summary");

        error.repr_mut().backtrace = Backtrace::force_capture();
        assert_eq!(error.backtrace().status(), BacktraceStatus::Captured);
        assert_eq!(error.to_string(), "summary");
    }

    #[cfg(any(test, feature = "index"))]
    #[test]
    fn map_io_leaves_non_io_errors_unchanged() {
        let detail = Error::detailed(ErrorKind::Decode, "not io");
        let mapped = detail.map_io(|_| panic!("should not wrap non-io error"));
        assert_eq!(mapped.kind(), ErrorKind::Decode);

        let parse_err = "x".parse::<u32>().unwrap_err();
        let detailed_cause = Error::serde_source("invalid u32", parse_err);
        let mapped = detailed_cause.map_io(|_| panic!("should not wrap serde error"));
        assert_eq!(mapped.kind(), ErrorKind::Serde);
    }
}
