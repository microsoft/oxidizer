// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::string::String;
use alloc::vec::Vec;
use core::error::Error;
use core::fmt;

use crate::build_error_entry::BuildErrorEntry;

/// An error caused by invalid resolver configuration.
///
/// Returned when an HTTP method token is invalid or when a generated resolver
/// builder finds invalid or missing dynamic route registrations.
///
/// # Examples
///
/// ```
/// use routerama::HttpMethod;
///
/// let error = HttpMethod::custom("BAD METHOD").expect_err("spaces are not allowed");
/// assert_eq!(error.invalid_http_method_value(), Some("BAD METHOD"));
/// ```
#[derive(Debug)]
pub struct ConfigurationError {
    kind: ConfigurationErrorKind,
}

#[derive(Debug)]
enum ConfigurationErrorKind {
    InvalidHttpMethod(String),
    Resolver(Vec<BuildErrorEntry>),
}

impl ConfigurationError {
    pub(crate) fn invalid_http_method(value: String) -> Self {
        Self {
            kind: ConfigurationErrorKind::InvalidHttpMethod(value),
        }
    }

    pub(crate) fn resolver(entries: Vec<BuildErrorEntry>) -> Self {
        Self {
            kind: ConfigurationErrorKind::Resolver(entries),
        }
    }

    /// Returns the rejected HTTP method, when method validation failed.
    #[must_use]
    pub fn invalid_http_method_value(&self) -> Option<&str> {
        match &self.kind {
            ConfigurationErrorKind::InvalidHttpMethod(value) => Some(value),
            ConfigurationErrorKind::Resolver(_) => None,
        }
    }

    /// Iterates the upstream errors retained from failed route registrations.
    ///
    /// Resolver construction may aggregate multiple failures, so this supplements
    /// [`core::error::Error::source`], which returns only the first cause.
    ///
    /// # Examples
    ///
    /// ```
    /// use routerama::{HttpMethod, resolver};
    ///
    /// fn record_cause(_cause: &(dyn core::error::Error + Send + Sync + 'static)) {}
    ///
    /// #[resolver]
    /// enum Api {
    ///     Book { book: String },
    /// }
    ///
    /// let error = Api::builder()
    ///     .add_book(HttpMethod::GET, "/books/{")
    ///     .build()
    ///     .expect_err("invalid path template");
    ///
    /// for cause in error.causes() {
    ///     record_cause(cause);
    /// }
    /// ```
    pub fn causes(&self) -> impl Iterator<Item = &(dyn Error + Send + Sync + 'static)> {
        let entries = match &self.kind {
            ConfigurationErrorKind::InvalidHttpMethod(_) => &[][..],
            ConfigurationErrorKind::Resolver(entries) => entries.as_slice(),
        };
        entries.iter().filter_map(BuildErrorEntry::source)
    }
}

impl fmt::Display for ConfigurationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ConfigurationErrorKind::InvalidHttpMethod(value) => {
                write!(f, "`{value}` is not a valid RFC 9110 HTTP method token")
            }
            ConfigurationErrorKind::Resolver(entries) => {
                f.write_str("failed to build resolver:")?;
                for entry in entries {
                    write!(f, "\n  - {entry}")?;
                }
                Ok(())
            }
        }
    }
}

impl Error for ConfigurationError {
    // Workspace test policy excludes direct Error::source() chain probing, so not every branch is asserted by tests.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        let cause: &(dyn Error + 'static) = self.causes().next()?;
        Some(cause)
    }
}
