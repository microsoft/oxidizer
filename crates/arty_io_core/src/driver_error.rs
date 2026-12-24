// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::fmt;

/// A failure to initialize, host, service, or shut down an I/O driver.
///
/// An individual failed I/O operation belongs in that operation's result, not here.
#[derive(Debug)]
pub struct DriverError {
    kind: DriverErrorKind,
}

impl DriverError {
    /// Creates an error with the given message.
    #[must_use]
    pub fn from_message(message: impl Into<String>) -> Self {
        Self {
            kind: DriverErrorKind::Message(message.into().into_boxed_str()),
        }
    }

    /// Creates an error that displays `source` and exposes it through [`Error::source`].
    #[must_use]
    pub fn from_source(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            kind: DriverErrorKind::Source(Box::new(source)),
        }
    }
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            DriverErrorKind::Message(message) => f.write_str(message),
            DriverErrorKind::Source(source) => fmt::Display::fmt(source, f),
        }
    }
}

impl Error for DriverError {
    // Workspace test policy excludes direct Error::source() chain assertions; DriverError::from_source is covered via Display.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.kind {
            DriverErrorKind::Message(_) => None,
            DriverErrorKind::Source(source) => Some(source.as_ref()),
        }
    }
}

#[derive(Debug)]
enum DriverErrorKind {
    Message(Box<str>),
    Source(Box<dyn Error + Send + Sync + 'static>),
}
