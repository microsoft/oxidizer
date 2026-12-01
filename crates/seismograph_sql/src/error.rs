// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::borrow::Cow;
use std::fmt;

/// An error from projecting, opening, saving, or querying a database.
///
/// [`std::error::Error::source`] exposes an underlying cause when available.
#[derive(Debug)]
pub struct Error {
    message: Cow<'static, str>,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
    backtrace: Backtrace,
    incompatible_database: bool,
}

impl Error {
    pub(crate) fn database(source: duckdb::Error) -> Self {
        Self::caused("database operation failed", source)
    }

    pub(crate) fn message(message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            message: message.into(),
            source: None,
            backtrace: Backtrace::capture(),
            incompatible_database: false,
        }
    }

    pub(crate) fn caused(message: impl Into<Cow<'static, str>>, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self {
            message: message.into(),
            source: Some(Box::new(source)),
            backtrace: Backtrace::capture(),
            incompatible_database: false,
        }
    }

    pub(crate) fn incompatible_database(message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            message: message.into(),
            source: None,
            backtrace: Backtrace::capture(),
            incompatible_database: true,
        }
    }

    /// Returns whether a valid database file uses an incompatible SQL schema.
    #[must_use]
    pub fn is_incompatible_database(&self) -> bool {
        self.incompatible_database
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

impl From<seismograph_model::Error> for Error {
    fn from(source: seismograph_model::Error) -> Self {
        Self::caused("snapshot value conversion failed", source)
    }
}
