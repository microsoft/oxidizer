// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;
use std::error::Error;
use std::fmt;
use std::io::ErrorKind;
use std::iter::successors;

/// Trait for errors that carry an [`ErrorLabel`].
pub trait Labeled {
    /// Returns the label attached to this error.
    fn label(&self) -> &ErrorLabel;
}

/// A low-cardinality label for an error, useful for metrics and logging.
///
/// # Cardinality requirements
///
/// Labels are intended for use as metric tag values and structured log fields.
/// Callers **must** ensure that every label they supply is:
///
/// - **Low-cardinality**: chosen from a small, bounded set of values known at
///   development time (e.g. `"timeout"`, `"connection_refused"`,
///   `"header_invalid"`). Dynamically-generated labels that grow without bound
///   (request IDs, timestamps, user-supplied strings, file paths, …) will cause
///   high-cardinality metric series and must be avoided.
/// - **Free of PII and high-entropy data**: labels may be exported to
///   monitoring systems and log sinks. Never include personal
///   information, credentials, or data that could identify individual users.
///
/// Labels can only be created from `&'static str` values, either via
/// [`from_static`](Self::from_static) or the [`From<&'static str>`] impl.
///
/// # Examples
///
/// ```rust
/// # use ohno::ErrorLabel;
/// // From a static string
/// let label: ErrorLabel = "timeout".into();
/// assert_eq!(label, "timeout");
/// ```
///
/// # Character restrictions
///
/// Stored label values contain only lower-case ASCII alphanumeric characters (`a`–`z`,
/// `0`–`9`), underscores (`_`), and dots (`.`).
///
/// The [`from_static`](Self::from_static) constructor validates the input on **debug
/// builds only**, in a `const` context the check surfaces as a compile-time error,
/// while in a non-const debug context it panics at runtime. On release builds the
/// validation is elided for performance.
///
/// # Naming conventions
///
/// Labels should follow **subject-first** naming: put the noun (subject) first,
/// then the state or condition. For example, prefer `"uri_invalid"` over
/// `"invalid_uri"`, and `"uri_missing"` over `"missing_uri"`. This keeps
/// related labels grouped together when sorted alphabetically.
///
/// Individual label values **should not** contain dots (`.`). Dots are reserved as
/// separators for multi-part labels produced by [`from_parts`](Self::from_parts)
/// and [`from_error_chain`](Self::from_error_chain). Using dots inside a single
/// label segment will interfere with the hierarchical structure of composite
/// labels.
#[derive(Clone, Eq, PartialEq, Hash, Debug, Default)]
pub struct ErrorLabel(Cow<'static, str>);

impl ErrorLabel {
    /// Creates a label from a static string literal.
    ///
    /// This is the preferred way to create a label from a known string at compile time.
    ///
    /// # Panics (debug builds only)
    ///
    /// On debug builds, panics if `label` contains characters other than lower-case ASCII
    /// alphanumeric, `_`, or `.`. When used in a `const` context the panic surfaces as a
    /// compile-time error. On release builds the validation is elided.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use ohno::ErrorLabel;
    /// const TIMEOUT: ErrorLabel = ErrorLabel::from_static("timeout");
    /// assert_eq!(TIMEOUT, "timeout");
    /// ```
    ///
    /// On debug builds, invalid characters cause a panic (a compile-time error in
    /// a `const` context):
    ///
    /// `ErrorLabel::from_static("has space")` is invalid because the value contains
    /// a space.
    #[must_use]
    pub const fn from_static(label: &'static str) -> Self {
        debug_assert!(
            is_valid_label(label),
            "ErrorLabel: value must contain only lower-case ASCII alphanumeric characters, '_', or '.'"
        );

        Self(Cow::Borrowed(label))
    }

    /// Creates a label by joining the parts with `.` as a separator.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use ohno::ErrorLabel;
    /// let label = ErrorLabel::from_parts(["http", "timeout"]);
    /// assert_eq!(label, "http.timeout");
    ///
    /// let label = ErrorLabel::from_parts(["a", "b", "c"]);
    /// assert_eq!(label, "a.b.c");
    /// ```
    #[must_use]
    pub fn from_parts(parts: impl IntoIterator<Item = impl Into<Self>>) -> Self {
        let mut parts = parts.into_iter().map(Into::into).filter(|v: &Self| !v.as_str().is_empty());
        let mut result = match parts.next() {
            Some(first) => String::from(first.as_str()),
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "The original return already calls Default for the same Self type.")]
            None => return Self::default(),
        };
        for part in parts {
            result.push('.');
            result.push_str(part.as_str());
        }
        Self(Cow::Owned(result))
    }

    /// Creates a label by walking the error chain and joining recognized labels with `.`.
    ///
    /// Traverses the chain of [`source`](Error::source) errors starting from `error`.
    /// For each error, `get_label` is called to extract an optional label.
    ///
    /// Unrecognized error types (where `get_label` returns `None`) are skipped. If no
    /// error in the chain is recognized, the returned label is empty.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use ohno::ErrorLabel;
    /// let io_err = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
    /// let label = ErrorLabel::from_error_chain(&io_err, |e| {
    ///     e.downcast_ref::<std::io::Error>()
    ///         .map(|io| ErrorLabel::from(io.kind()))
    /// });
    /// assert_eq!(label, "connection_refused");
    /// ```
    #[must_use]
    pub fn from_error_chain(error: &(dyn Error + 'static), mut get_label: impl FnMut(&(dyn Error + 'static)) -> Option<Self>) -> Self {
        // If the error has no source, return its label directly.
        if error.source().is_none() {
            return get_label(error).unwrap_or_default();
        }

        let chain = successors(Some(error), |e| (*e).source()).filter_map(get_label);

        Self::from_parts(chain)
    }

    /// Returns the label as a string slice.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use ohno::ErrorLabel;
    /// let label: ErrorLabel = "timeout".into();
    /// assert_eq!(label.as_str(), "timeout");
    /// ```
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the label and returns [`Cow<'static, str>`].
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use ohno::ErrorLabel;
    /// use std::borrow::Cow;
    ///
    /// let label: ErrorLabel = "timeout".into();
    /// let cow: Cow<'static, str> = label.into_cow();
    /// assert_eq!(cow, "timeout");
    /// ```
    #[must_use]
    pub fn into_cow(self) -> Cow<'static, str> {
        self.0
    }

    #[cfg_attr(coverage_nightly, coverage(off))] // it includes an unreachable variant and it's fully covered by tests
    const fn from_io(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::NotFound => Self::from_static("not_found"),
            ErrorKind::PermissionDenied => Self::from_static("permission_denied"),
            ErrorKind::ConnectionRefused => Self::from_static("connection_refused"),
            ErrorKind::ConnectionReset => Self::from_static("connection_reset"),
            ErrorKind::HostUnreachable => Self::from_static("host_unreachable"),
            ErrorKind::NetworkUnreachable => Self::from_static("network_unreachable"),
            ErrorKind::ConnectionAborted => Self::from_static("connection_aborted"),
            ErrorKind::NotConnected => Self::from_static("not_connected"),
            ErrorKind::AddrInUse => Self::from_static("addr_in_use"),
            ErrorKind::AddrNotAvailable => Self::from_static("addr_not_available"),
            ErrorKind::NetworkDown => Self::from_static("network_down"),
            ErrorKind::BrokenPipe => Self::from_static("broken_pipe"),
            ErrorKind::AlreadyExists => Self::from_static("already_exists"),
            ErrorKind::WouldBlock => Self::from_static("would_block"),
            ErrorKind::NotADirectory => Self::from_static("not_directory"),
            ErrorKind::IsADirectory => Self::from_static("is_directory"),
            ErrorKind::DirectoryNotEmpty => Self::from_static("directory_not_empty"),
            ErrorKind::ReadOnlyFilesystem => Self::from_static("read_only_filesystem"),
            ErrorKind::StaleNetworkFileHandle => Self::from_static("stale_network_file_handle"),
            ErrorKind::InvalidInput => Self::from_static("invalid_input"),
            ErrorKind::InvalidData => Self::from_static("invalid_data"),
            ErrorKind::TimedOut => Self::from_static("timed_out"),
            ErrorKind::WriteZero => Self::from_static("write_zero"),
            ErrorKind::StorageFull => Self::from_static("storage_full"),
            ErrorKind::NotSeekable => Self::from_static("not_seekable"),
            ErrorKind::QuotaExceeded => Self::from_static("quota_exceeded"),
            ErrorKind::FileTooLarge => Self::from_static("file_too_large"),
            ErrorKind::ResourceBusy => Self::from_static("resource_busy"),
            ErrorKind::ExecutableFileBusy => Self::from_static("executable_file_busy"),
            ErrorKind::Deadlock => Self::from_static("deadlock"),
            ErrorKind::CrossesDevices => Self::from_static("crosses_devices"),
            ErrorKind::TooManyLinks => Self::from_static("too_many_links"),
            ErrorKind::InvalidFilename => Self::from_static("invalid_filename"),
            ErrorKind::ArgumentListTooLong => Self::from_static("argument_list_too_long"),
            ErrorKind::Interrupted => Self::from_static("interrupted"),
            ErrorKind::Unsupported => Self::from_static("unsupported"),
            ErrorKind::UnexpectedEof => Self::from_static("unexpected_eof"),
            ErrorKind::OutOfMemory => Self::from_static("out_of_memory"),
            ErrorKind::Other => Self::from_static("other"),
            _ => Self::from_static("unknown"),
        }
    }
}

impl fmt::Display for ErrorLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl From<&'static str> for ErrorLabel {
    fn from(s: &'static str) -> Self {
        Self::from_static(s)
    }
}

impl From<ErrorLabel> for Cow<'static, str> {
    fn from(s: ErrorLabel) -> Self {
        s.into_cow()
    }
}

impl PartialEq<str> for ErrorLabel {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for ErrorLabel {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl AsRef<str> for ErrorLabel {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<ErrorKind> for ErrorLabel {
    /// Creates a label from an IO error kind.
    ///
    /// Maps each [`ErrorKind`] variant to a `snake_case` string label suitable for use as a
    /// metric tag. Unrecognized variants (e.g. future additions to [`ErrorKind`]) are mapped
    /// to `"unknown"` to keep the label set low-cardinality.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use ohno::ErrorLabel;
    /// use std::io::ErrorKind;
    ///
    /// let label = ErrorLabel::from(ErrorKind::TimedOut);
    /// assert_eq!(label, "timed_out");
    ///
    /// let label = ErrorLabel::from(ErrorKind::ConnectionRefused);
    /// assert_eq!(label, "connection_refused");
    /// ```
    fn from(kind: ErrorKind) -> Self {
        Self::from_io(kind)
    }
}

const fn is_valid_label_char(b: u8) -> bool {
    match b {
        b'_' | b'.' => true,
        _ if b.is_ascii_uppercase() => false,
        _ => b.is_ascii_alphanumeric(),
    }
}

const fn is_valid_label(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !is_valid_label_char(bytes[i]) {
            return false;
        }
        i += 1;
    }

    true
}
