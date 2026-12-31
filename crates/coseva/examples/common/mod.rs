// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared application-boundary error helper for `coseva` examples.

use std::error::Error;
use std::fmt;

/// Application-boundary error carrying operation context and an underlying cause.
pub(crate) struct AppError {
    context: String,
    source: Box<dyn Error + Send + Sync>,
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.source)
    }
}

impl fmt::Debug for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Error for AppError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Attaches operation context to a fallible step in an example.
pub(crate) trait ResultExt<T> {
    /// Wraps an error in [`AppError`] with a human-readable operation description.
    fn context(self, context: impl fmt::Display) -> Result<T, AppError>;
}

impl<T, E> ResultExt<T> for Result<T, E>
where
    E: Into<Box<dyn Error + Send + Sync>>,
{
    fn context(self, context: impl fmt::Display) -> Result<T, AppError> {
        self.map_err(|source| AppError {
            context: context.to_string(),
            source: source.into(),
        })
    }
}
