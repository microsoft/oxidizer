// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::borrow::Cow;
use std::fmt;

/// An error from snapshot translation or indexed event lookup.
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
        Self {
            kind,
            message: message.into(),
            source,
            backtrace: Backtrace::capture(),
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
