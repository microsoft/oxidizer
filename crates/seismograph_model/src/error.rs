// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::borrow::Cow;
use std::fmt;

/// An error from model construction or event selection.
pub struct Error {
    kind: ErrorKind,
    message: Cow<'static, str>,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
    backtrace: Backtrace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ErrorKind {
    InvalidRange,
    UnavailableClock,
    InvalidSource,
    UnsupportedValue,
}

impl Error {
    pub(crate) fn message(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorKind::UnsupportedValue, message, None)
    }

    pub(crate) fn source(message: impl Into<Cow<'static, str>>, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::new(ErrorKind::InvalidSource, message, Some(Box::new(source)))
    }

    pub(crate) fn invalid_source(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorKind::InvalidSource, message, None)
    }

    pub(crate) fn invalid_range() -> Self {
        Self::new(ErrorKind::InvalidRange, "event interval start exceeds its end", None)
    }

    pub(crate) fn instant_out_of_range() -> Self {
        Self::new(
            ErrorKind::UnsupportedValue,
            "event timestamp cannot be represented as a platform instant",
            None,
        )
    }

    pub(crate) fn unavailable_clock() -> Self {
        Self::new(ErrorKind::UnavailableClock, "capture timestamp clock is unavailable", None)
    }

    fn new(kind: ErrorKind, message: impl Into<Cow<'static, str>>, source: Option<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::with_backtrace(kind, message, source, Backtrace::capture())
    }

    fn with_backtrace(
        kind: ErrorKind,
        message: impl Into<Cow<'static, str>>,
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
        backtrace: Backtrace,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            source,
            backtrace,
        }
    }

    /// Returns true when an interval starts after it ends.
    #[must_use]
    pub fn is_invalid_range(&self) -> bool {
        self.kind == ErrorKind::InvalidRange
    }

    /// Returns true when a time query needs clock metadata that is unavailable.
    #[must_use]
    pub fn is_clock_unavailable(&self) -> bool {
        self.kind == ErrorKind::UnavailableClock
    }

    /// Returns true when a known source section is invalid.
    #[must_use]
    pub fn is_invalid_source(&self) -> bool {
        self.kind == ErrorKind::InvalidSource
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", &self.kind)
            .field("message", &self.message)
            .field("source", &self.source)
            .field("backtrace", &self.backtrace)
            .finish()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        if self.backtrace.status() == BacktraceStatus::Captured {
            write!(f, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::fmt::Write as _;

    use super::{Error, ErrorKind};

    struct FailingWriter(&'static str);

    impl std::fmt::Write for FailingWriter {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            if s == self.0 { Err(std::fmt::Error) } else { Ok(()) }
        }
    }

    fn assert_display_failure_is_propagated(error: &Error, rejected: &'static str) {
        let mut writer = FailingWriter(rejected);
        assert!(write!(&mut writer, "{error}").is_err());
    }

    #[test]
    fn unsupported_timestamp_errors_keep_their_kind_and_diagnostics() {
        let error = Error::instant_out_of_range();
        assert!(!error.is_invalid_range());
        assert!(!error.is_clock_unavailable());
        assert!(!error.is_invalid_source());
        assert!(error.source().is_none());
        assert!(error.to_string().contains("platform instant"));
        assert!(format!("{error:?}").contains("UnsupportedValue"));
    }

    #[test]
    fn captured_backtraces_are_included_in_display_output() {
        let error = Error::with_backtrace(
            ErrorKind::UnsupportedValue,
            "failed",
            None,
            std::backtrace::Backtrace::force_capture(),
        );
        #[cfg(miri)]
        assert_eq!(error.backtrace.status(), std::backtrace::BacktraceStatus::Captured);
        #[cfg(not(miri))]
        {
            let display = error.to_string();
            assert!(display.starts_with("failed\n"));
            assert!(display.lines().count() > 1);
        }
    }

    #[test]
    fn display_propagates_writer_failures() {
        let error = Error::with_backtrace(ErrorKind::UnsupportedValue, "failed", None, std::backtrace::Backtrace::disabled());
        assert_display_failure_is_propagated(&error, "failed");

        let error = Error::with_backtrace(
            ErrorKind::UnsupportedValue,
            "failed",
            Some(Box::new(std::io::Error::other("cause"))),
            std::backtrace::Backtrace::disabled(),
        );
        assert_display_failure_is_propagated(&error, "cause");

        let error = Error::with_backtrace(
            ErrorKind::UnsupportedValue,
            "failed",
            None,
            std::backtrace::Backtrace::force_capture(),
        );
        assert_display_failure_is_propagated(&error, "\n");
    }
}
