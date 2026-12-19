// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::fmt;

/// An error returned when resolving an HTTP method and path.
///
/// [`Display`](fmt::Display) escapes control characters, bounds path previews
/// without splitting UTF-8 characters, and omits any `?query` or `#fragment`
/// suffix on [`InvalidPath`](Self::InvalidPath). Previews still render ordinary
/// path text and can contain sensitive request-path data; apply your
/// application's logging and redaction policy before recording them. Call
/// [`path`](Self::path) when you need the original request slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResolveError<'p> {
    /// The input contained a query (`?`) or fragment (`#`) delimiter and was
    /// therefore not a URI path.
    InvalidPath(&'p str),

    /// No static or dynamic route matched the request.
    ///
    /// Contains the unmatched request path.
    NotFound(&'p str),

    /// A required capture was absent from a matched route.
    MissingCapture(&'static str),

    /// A captured value could not be parsed into its field type.
    InvalidCapture(&'static str),

    /// A captured value contained malformed percent encoding or decoded to
    /// invalid UTF-8.
    UndecodableCapture(&'static str),
}

impl<'p> ResolveError<'p> {
    /// Returns the request path for path-related errors.
    #[must_use]
    pub fn path(&self) -> Option<&'p str> {
        match self {
            Self::InvalidPath(path) | Self::NotFound(path) => Some(path),
            Self::MissingCapture(_) | Self::InvalidCapture(_) | Self::UndecodableCapture(_) => None,
        }
    }

    /// Returns the affected capture field, if capture extraction failed.
    #[must_use]
    pub fn field(&self) -> Option<&'static str> {
        match self {
            Self::InvalidPath(_) | Self::NotFound(_) => None,
            Self::MissingCapture(field) | Self::InvalidCapture(field) | Self::UndecodableCapture(field) => Some(field),
        }
    }
}

const MAX_DISPLAY_PATH_BYTES: usize = 256;

fn write_sanitized_path(f: &mut fmt::Formatter<'_>, path: &str) -> fmt::Result {
    let mut plain_start = 0;
    let mut written = 0;
    for (index, ch) in path.char_indices() {
        let rendered_len = if ch.is_control() { ch.escape_debug().len() } else { ch.len_utf8() };
        if written + rendered_len > MAX_DISPLAY_PATH_BYTES {
            f.write_str(&path[plain_start..index])?;
            return f.write_str("... (truncated)");
        }
        written += rendered_len;
        if ch.is_control() {
            f.write_str(&path[plain_start..index])?;
            fmt::Display::fmt(&ch.escape_debug(), f)?;
            plain_start = index + ch.len_utf8();
        }
    }
    f.write_str(&path[plain_start..])
}

impl fmt::Display for ResolveError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(path) => {
                f.write_str("expected a URI path without a query or fragment, got `")?;
                // #[gamma::skip(collection.reverse_array, reason = "str::find searches for the earliest byte matching any character in the slice regardless of element order")]
                if let Some(delim) = path.find(['?', '#']) {
                    write_sanitized_path(f, &path[..delim])?;
                    f.write_str("` (query or fragment omitted)")
                } else {
                    write_sanitized_path(f, path)?;
                    f.write_str("`")
                }
            }
            Self::NotFound(path) => {
                f.write_str("no route matched path `")?;
                write_sanitized_path(f, path)?;
                f.write_str("`")
            }
            Self::MissingCapture(field) => write!(f, "missing capture for field `{field}`"),
            Self::InvalidCapture(field) => write!(f, "failed to parse capture for field `{field}`"),
            Self::UndecodableCapture(field) => write!(f, "failed to percent-decode capture for field `{field}`"),
        }
    }
}

impl core::error::Error for ResolveError<'_> {}
