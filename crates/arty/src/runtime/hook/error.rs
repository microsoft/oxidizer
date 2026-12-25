// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error as StdError;
use std::fmt::{self, Display};
use std::io;

use crate::runtime;

/// An error returned by a [hook](crate::runtime::hook) callback.
///
/// Create one with [`new`](Self::new) from an error or a message, or convert from [`io::Error`] or
/// [`runtime::Error`]. Returning a hook error stops the runtime.
///
/// # Examples
///
/// ```
/// use arty::runtime::hook;
///
/// let error = hook::Error::new("failed to initialize worker context");
/// assert_eq!(error.to_string(), "failed to initialize worker context");
/// ```
#[derive(Debug)]
pub struct Error {
    source: Box<dyn StdError + Send + Sync>,
}

impl Error {
    /// Creates an error from `source`, which can be an error or a message.
    #[must_use]
    pub fn new(source: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self { source: source.into() }
    }

    /// Returns the error that `Runtime::stop` reports, with the source of this error.
    pub(crate) fn into_runtime_error(self) -> runtime::Error {
        match self.source.downcast::<runtime::Error>() {
            Ok(error) => *error,
            Err(source) => runtime::Error::new(source),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::new(error)
    }
}

impl From<runtime::Error> for Error {
    fn from(error: runtime::Error) -> Self {
        Self::new(error)
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(self.source.as_ref(), f)
    }
}

impl StdError for Error {
    // `Error::source()` is non-contractual error-chain metadata not asserted by tests.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.source.as_ref())
    }
}
