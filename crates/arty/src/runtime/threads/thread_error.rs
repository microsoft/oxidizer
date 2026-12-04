// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error as StdError;
use std::fmt::{self, Display};
use std::io;

use crate::runtime::Error;

/// An error of a [`Pool`](crate::runtime::threads::Pool) that cannot start its threads, or of a
/// [hook](crate::runtime::hook) callback.
///
/// Create one with [`new`](Self::new) from an error or a message. The `?` operator also converts an
/// [`io::Error`], for example from [`std::thread::Builder::spawn`], and the [`Error`] of
/// [`ThreadRegistry::attach_worker`](crate::runtime::threads::ThreadRegistry::attach_worker).
/// For a pool, [`RuntimeBuilder::build`](crate::runtime::RuntimeBuilder::build) then returns an
/// [`Error`] with the same message and source. For a hook, the runtime stops, and
/// [`Runtime::stop`](crate::runtime::Runtime::stop) returns an [`Error`] with the same message.
///
/// # Examples
///
/// ```
/// use arty::runtime::threads::ThreadError;
///
/// let error = ThreadError::new("memory region 1 has no processors");
/// assert_eq!(error.to_string(), "memory region 1 has no processors");
/// ```
#[derive(Debug)]
pub struct ThreadError {
    source: Box<dyn StdError + Send + Sync>,
}

impl ThreadError {
    /// Creates an error from `source`, which can be an error or a message.
    #[must_use]
    pub fn new(source: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self { source: source.into() }
    }

    /// Returns the error that `RuntimeBuilder::build` or `Runtime::stop` reports, with the source of
    /// this error.
    pub(crate) fn into_runtime_error(self) -> Error {
        match self.source.downcast::<Error>() {
            Ok(error) => *error,
            Err(source) => Error::new(source),
        }
    }
}

impl From<io::Error> for ThreadError {
    fn from(error: io::Error) -> Self {
        Self::new(error)
    }
}

impl From<Error> for ThreadError {
    fn from(error: Error) -> Self {
        Self::new(error)
    }
}

impl Display for ThreadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(self.source.as_ref(), f)
    }
}

impl StdError for ThreadError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.source.as_ref())
    }
}
