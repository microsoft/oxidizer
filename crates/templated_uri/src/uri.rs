// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Types and traits that constitute a Uri.

use std::cell::Cell;
use std::fmt;
use std::fmt::{Debug, Formatter, Write};
use std::str::FromStr;

use data_privacy::{DataClass, RedactedDebug, RedactedDisplay, Redactor, Sensitive};
use http::uri::{Parts, PathAndQuery as HttpPathAndQuery};

use crate::error::UriError;
use crate::{BasePath, BaseUri, Origin, PathAndQuery};

/// Target URI for HTTP requests, with optional [`BaseUri`] and [`PathAndQuery`] components.
///
/// A [`Uri`] can be constructed with or without a [`BaseUri`], and can wrap a
/// templated path produced by a [`PathAndQueryTemplate`](crate::PathAndQueryTemplate) for dynamic
/// URI generation. When a [`Uri`] includes an authority, it must also include a
/// valid scheme ([RFC 3986, section 3](https://www.rfc-editor.org/rfc/rfc3986.html#section-3)
/// and [RFC 9112, section 3.2.3](https://www.rfc-editor.org/rfc/rfc9112.html#section-3.2.3)),
/// and the authority must not contain userinfo (`@`) or an invalid port
/// (see [`Origin::try_from_parts`]).
///
/// ```
/// use templated_uri::{BaseUri, PathAndQuery, Uri};
/// let base_uri = BaseUri::from_static("http://example.com");
/// let path = PathAndQuery::from_static("/path?query=1");
/// let uri: Uri = Uri::new().with_base(base_uri).with_path_and_query(path);
/// ```
///
/// ```
/// use templated_uri::{BaseUri, Uri, templated};
///
/// #[templated(template = "/example.com/{param}", unredacted)]
/// #[derive(Clone)]
/// struct MyTemplate {
///     param: usize,
/// }
///
/// let my_template = MyTemplate { param: 42 };
/// let base_uri = BaseUri::from_static("http://example.com");
/// let uri: Uri = Uri::new()
///     .with_path_and_query(my_template)
///     .with_base(base_uri);
/// ```
#[derive(Clone)]
pub struct Uri {
    /// The base of the URI, which includes scheme, authority and path prefix
    pub(crate) base_uri: Option<BaseUri>,
    /// The path and query of the URI.
    pub(crate) path_and_query: Option<PathAndQuery>,
}

impl Default for Uri {
    fn default() -> Self {
        Self::new()
    }
}

impl Uri {
    /// The privacy classification used for URI strings whose individual parts
    /// have not been further classified.
    pub const DATA_CLASS: DataClass = DataClass::new(env!("CARGO_PKG_NAME"), "unknown_uri");

    /// Creates a new, empty [`Uri`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            base_uri: None,
            path_and_query: None,
        }
    }

    /// Creates a new [`Uri`] from a static string.
    ///
    /// # Panics
    ///
    /// Panics if the string is not a valid URI, includes a scheme-less
    /// authority, or has an invalid scheme or authority such as userinfo (`@`)
    /// or an out-of-range port. Use this constructor with compile-time
    /// constants. Use [`Uri::from_str`] for fallible parsing.
    ///
    /// ```
    /// use templated_uri::Uri;
    ///
    /// let uri = Uri::from_static("https://example.com/path?query=1");
    /// ```
    #[must_use]
    pub fn from_static(uri: &'static str) -> Self {
        Self::try_from(http::Uri::from_static(uri)).expect("static str is not a valid URI")
    }

    /// Creates a new [`Uri`] from a [`BaseUri`] and a [`PathAndQuery`].
    ///
    /// ```
    /// use templated_uri::{BaseUri, PathAndQuery, Uri};
    ///
    /// let base = BaseUri::from_static("http://example.com");
    /// let path_and_query = PathAndQuery::from(http::uri::PathAndQuery::from_static("/path?query=1"));
    /// let uri = Uri::from_parts(base, path_and_query);
    /// ```
    #[must_use]
    pub fn from_parts(base: impl Into<Option<BaseUri>>, path_and_query: impl Into<Option<PathAndQuery>>) -> Self {
        Self {
            base_uri: base.into(),
            path_and_query: path_and_query.into(),
        }
    }

    /// Consumes the `Uri` and returns its optional [`BaseUri`] and [`PathAndQuery`] components.
    ///
    /// ```
    /// use templated_uri::{BaseUri, PathAndQuery, Uri};
    ///
    /// let base = BaseUri::from_static("http://example.com");
    /// let path_and_query = PathAndQuery::from(http::uri::PathAndQuery::from_static("/path?query=1"));
    /// let uri = Uri::from_parts(base.clone(), path_and_query.clone());
    ///
    /// let (got_base, got_path_and_query) = uri.into_parts();
    /// assert_eq!(got_base, Some(base));
    /// assert!(got_path_and_query.is_some());
    /// ```
    #[must_use]
    pub fn into_parts(self) -> (Option<BaseUri>, Option<PathAndQuery>) {
        (self.base_uri, self.path_and_query)
    }

    /// Sets the path-and-query component of this `Uri` and returns the updated value.
    #[must_use]
    pub fn with_path_and_query(self, path_and_query: impl Into<PathAndQuery>) -> Self {
        Self {
            path_and_query: Some(path_and_query.into()),
            ..self
        }
    }

    /// Sets the [`BaseUri`] of this `Uri` and returns the updated value.
    #[must_use]
    pub fn with_base(self, base: impl Into<BaseUri>) -> Self {
        Self {
            base_uri: Some(base.into()),
            ..self
        }
    }

    /// Returns the [`PathAndQuery`] for this URI, if any.
    ///
    /// To obtain the validated [`http::uri::PathAndQuery`] use
    /// [`http::uri::PathAndQuery::try_from`] on the returned value (or directly on the [`Uri`]).
    #[must_use]
    pub fn to_path_and_query(&self) -> Option<PathAndQuery> {
        self.path_and_query.clone()
    }

    /// Materializes into an [`http::Uri`], reusing an already-rendered path-and-query instead
    /// of re-rendering the templated path of this URI.
    ///
    /// This is the request hot-path counterpart of [`http::Uri::try_from`]: when a caller has
    /// already rendered the path once (e.g. at request-build time) and only the [`BaseUri`] may
    /// have changed since (as happens during routing, which swaps the base but never the path),
    /// it can pass that rendering here to join it onto the base without paying for a second
    /// template render.
    ///
    /// `rendered` must be the standalone rendering of the path-and-query of this URI - exactly
    /// what [`http::uri::PathAndQuery::try_from`] produces from the [`PathAndQuery`] of this
    /// URI - and must be `Some` if and only if the URI has a path. The result is byte-identical
    /// to [`http::Uri::try_from`] of the same URI.
    /// Accepts either a bare `&http::uri::PathAndQuery` (coerced to `Some`) or `None`.
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if `rendered`'s presence does not match whether this URI has a
    /// path (a caller contract violation that would otherwise silently drop or introduce a
    /// path), or if the rendered path and base cannot be assembled into a valid [`http::Uri`].
    pub fn to_http_uri<'a>(&self, rendered: impl Into<Option<&'a HttpPathAndQuery>>) -> Result<http::Uri, UriError> {
        let rendered = rendered.into();
        // Reject the contract violation explicitly: a mismatch here would silently drop this
        // URI's path (rendered `None` against a path) or splice in a stray one, yielding an
        // `http::Uri` that does not correspond to `self`.
        if self.path_and_query.is_some() != rendered.is_some() {
            return Err(UriError::invalid_uri(
                "rendered path must be provided if and only if the URI has a path",
            ));
        }
        match (self.base_uri.as_ref(), rendered) {
            // Join the already-rendered path onto the base without re-rendering the template.
            (Some(base), Some(path)) => base.build_http_uri_inner(path),
            (Some(base), None) => Ok(base.clone().into()),
            // No base: assemble the (possibly absent) rendered path directly, mirroring
            // `TryFrom<Uri>`'s base-less branch exactly.
            (None, rendered) => {
                let mut parts = Parts::default();
                parts.path_and_query = rendered.cloned();
                http::Uri::from_parts(parts).map_err(Into::into)
            }
        }
    }

    /// Returns the URI as a [`Sensitive`] string, classified under [`Uri::DATA_CLASS`].
    ///
    /// This shadows [`ToString::to_string`] to ensure callers receive a classified value
    /// rather than a plain `String`. Use [`Sensitive::declassify_ref`] (or the
    /// [`RedactedDisplay`] impl) when you need access to the underlying text.
    pub fn to_string(&self) -> Sensitive<String> {
        let mut path = self.base_uri.as_ref().map(ToString::to_string).unwrap_or_default();

        match self.path_and_query.as_ref().map(PathAndQuery::to_string) {
            // If there is a base URI, trim the leading slash from the path and query to avoid double slashes.
            Some(pq) if self.base_uri.is_some() => path.push_str(pq.declassify_ref().trim_start_matches('/')),
            Some(pq) => path.push_str(pq.declassify_ref()),
            None => {}
        }

        Sensitive::new(path, Self::DATA_CLASS)
    }
}

impl RedactedDisplay for Uri {
    /// Writes the base URI without redaction. Then writes the path and the query, redacted according to their data
    /// classes, without the slashes that the request drops when it joins them to the base path.
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter) -> fmt::Result {
        match (&self.base_uri, &self.path_and_query) {
            (Some(base_uri), Some(path_and_query)) => {
                RedactedDisplay::fmt(base_uri, redactor, f)?;
                let in_leading_slashes = Cell::new(true);
                let path_redactor = PathRedactor {
                    redactor,
                    in_leading_slashes: &in_leading_slashes,
                };
                let path_and_query = fmt::from_fn(|f| RedactedDisplay::fmt(path_and_query, &path_redactor, f));
                write!(
                    LeadingSlashTrimmer {
                        formatter: f,
                        in_leading_slashes: &in_leading_slashes,
                    },
                    "{path_and_query}"
                )
            }
            (Some(base_uri), None) => RedactedDisplay::fmt(base_uri, redactor, f),
            (None, Some(path_and_query)) => RedactedDisplay::fmt(path_and_query, redactor, f),
            (None, None) => Ok(()),
        }
    }
}

impl RedactedDebug for Uri {
    fn fmt(&self, redactor: &dyn Redactor, f: &mut Formatter) -> fmt::Result {
        RedactedDisplay::fmt(self, redactor, f)
    }
}

impl TryFrom<http::Uri> for Uri {
    type Error = UriError;

    /// Converts an [`http::Uri`] into a [`Uri`].
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if the URI includes an authority without a
    /// scheme ([RFC 3986, section 3](https://www.rfc-editor.org/rfc/rfc3986.html#section-3)
    /// and [RFC 9112, section 3.2.3](https://www.rfc-editor.org/rfc/rfc9112.html#section-3.2.3)),
    /// or if the scheme or authority is not valid for an [`Origin`]
    /// (see [`Origin::try_from_parts`]).
    fn try_from(uri: http::Uri) -> Result<Self, Self::Error> {
        let parts = uri.into_parts();
        let path_and_query = parts.path_and_query.map(PathAndQuery::from);

        match (parts.scheme, parts.authority) {
            (Some(scheme), Some(authority)) => {
                let origin = Origin::try_from_parts(scheme, authority)?;
                let base_uri = BaseUri::from_parts(origin, BasePath::default());
                Ok(Self {
                    base_uri: Some(base_uri),
                    path_and_query,
                })
            }
            (None, None) => Ok(Self {
                base_uri: None,
                path_and_query,
            }),
            // RFC 3986, section 3 requires a scheme on every URI; RFC 9112,
            // section 3.2.3 limits scheme-less authority-form targets to
            // CONNECT requests, which `Uri` cannot represent.
            _ => Err(UriError::invalid_uri("URI authority requires a scheme")),
        }
    }
}

impl Debug for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut dbg = f.debug_struct("Uri");
        if let Some(base_uri) = &self.base_uri {
            dbg.field("base_uri", base_uri);
        }
        dbg.field("path_and_query", &self.path_and_query).finish()
    }
}

impl FromStr for Uri {
    type Err = UriError;

    /// Parses a [`Uri`] from a string.
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if the string is not a valid URI, includes an
    /// authority without a scheme, or has a scheme or authority that is invalid
    /// for an [`Origin`] (such as userinfo `@` or an out-of-range port). See
    /// [`Origin::try_from_parts`] for the full authority rules.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let uri: http::Uri = http::Uri::from_str(s)?;
        uri.try_into()
    }
}

impl TryFrom<&str> for Uri {
    type Error = UriError;

    /// Parses a [`Uri`] from a string slice.
    ///
    /// # Errors
    ///
    /// See [`Uri::from_str`].
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::from_str(value)
    }
}

impl TryFrom<String> for Uri {
    type Error = UriError;

    /// Parses a [`Uri`] from an owned `String`.
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if the string is not a valid URI.
    fn try_from(s: String) -> Result<Self, Self::Error> {
        let uri = http::Uri::try_from(s)?;
        uri.try_into()
    }
}

/// Deserializes a [`Uri`] from a string, validating it via [`Uri::try_from`].
///
/// Only a [`Deserialize`](serde::Deserialize) impl is provided: [`Uri`] is a
/// privacy-classified type with no plain [`Display`](std::fmt::Display)/[`Serialize`](serde::Serialize),
/// so values are read in but never serialized back out as plain text. Use the
/// redaction APIs to render a [`Uri`].
#[cfg(any(test, feature = "serde"))]
impl<'de> serde::Deserialize<'de> for Uri {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::try_from(s).map_err(serde::de::Error::custom)
    }
}

impl TryFrom<Uri> for http::Uri {
    type Error = UriError;

    /// Converts a [`Uri`] into an [`http::Uri`].
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if the templated path fails to materialize into a valid
    /// path-and-query, or if the resulting parts cannot be assembled into an [`http::Uri`].
    fn try_from(value: Uri) -> Result<Self, Self::Error> {
        let Uri { base_uri, path_and_query } = value;

        match (base_uri, path_and_query) {
            // Hot path: render, join onto the base, and validate in a single pass instead of
            // materializing the path into a standalone `http::PathAndQuery` first.
            (Some(base_uri), Some(pq)) => base_uri.build_http_uri_from_paq(&pq),
            (Some(base_uri), None) => Ok(base_uri.into()),
            (None, pq) => {
                let path_and_query = pq.map(|pq| HttpPathAndQuery::try_from(&pq)).transpose()?;
                let mut parts = Parts::default();
                parts.path_and_query = path_and_query;
                Self::from_parts(parts).map_err(Into::into)
            }
        }
    }
}

impl From<BaseUri> for Uri {
    fn from(value: BaseUri) -> Self {
        Self {
            base_uri: Some(value),
            path_and_query: None,
        }
    }
}

impl From<http::uri::PathAndQuery> for Uri {
    fn from(value: http::uri::PathAndQuery) -> Self {
        Self {
            base_uri: None,
            path_and_query: Some(PathAndQuery::from(value)),
        }
    }
}

impl TryFrom<Uri> for HttpPathAndQuery {
    type Error = UriError;

    /// Extracts the [`HttpPathAndQuery`] from a [`Uri`].
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if the URI has no path component, or if the templated path
    /// fails to materialize into a valid path-and-query.
    fn try_from(uri: Uri) -> Result<Self, Self::Error> {
        let Uri { path_and_query, .. } = uri;
        let path_and_query = path_and_query.ok_or_else(|| UriError::invalid_uri("URI does not have a path and query component"))?;

        Self::try_from(&path_and_query)
    }
}

/// Writes text to a formatter without the slashes at the start of the path. The base path ends with a slash, so the
/// request joins the path to it without these slashes.
struct LeadingSlashTrimmer<'a, 'f> {
    formatter: &'a mut Formatter<'f>,
    in_leading_slashes: &'a Cell<bool>,
}

impl Write for LeadingSlashTrimmer<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let s = if self.in_leading_slashes.get() {
            s.trim_start_matches('/')
        } else {
            s
        };
        if !s.is_empty() {
            self.in_leading_slashes.set(false);
        }
        self.formatter.write_str(s)
    }
}

/// Redacts each value of the path and the query with `redactor`. Then sets `in_leading_slashes` to `false` if the value
/// has a character other than a slash, because [`LeadingSlashTrimmer`] does not see a value that `redactor` erases.
struct PathRedactor<'a> {
    redactor: &'a dyn Redactor,
    in_leading_slashes: &'a Cell<bool>,
}

impl Redactor for PathRedactor<'_> {
    fn redacts(&self, data_class: &DataClass) -> bool {
        self.redactor.redacts(data_class)
    }

    fn redact(&self, data_class: &DataClass, value: &str, output: &mut dyn Write) -> fmt::Result {
        let result = self.redactor.redact(data_class, value, output);
        if value.contains(|character| character != '/') {
            self.in_leading_slashes.set(false);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use data_privacy::{RedactedToString, RedactionEngine};

    use super::*;

    #[test]
    fn test_uri_from_base_uri() {
        let base = BaseUri::from_static("https://example.com/api/");
        let uri: Uri = base.into();
        assert_eq!(uri.to_string().declassify_ref(), "https://example.com/api/");
        assert!(uri.to_path_and_query().is_none());
    }

    #[test]
    fn test_uri_from_http_path_and_query() {
        // Catches mutation that replaces the From<http::uri::PathAndQuery> impl
        // with `Default::default()`: the resulting Uri must carry the original
        // path-and-query rather than being empty.
        let paq = http::uri::PathAndQuery::from_static("/path?query=1");
        let uri: Uri = paq.into();
        assert!(uri.base_uri.is_none());
        assert_eq!(uri.to_string().declassify_ref(), "/path?query=1");
        assert_eq!(
            HttpPathAndQuery::try_from(uri).ok(),
            Some(HttpPathAndQuery::from_static("/path?query=1"))
        );
    }

    #[test]
    fn from_static_parses_full_uri() {
        let uri = Uri::from_static("https://example.com/path?query=1");
        assert_eq!(uri.to_string().declassify_ref(), "https://example.com/path?query=1");
    }

    #[test]
    fn to_http_uri_matches_try_from() {
        // `to_http_uri` (the request hot-path reuse point) must produce a
        // byte-identical `http::Uri` to `TryFrom<Uri>` across every base/path combination,
        // when handed the standalone rendering of the path of the URI.
        let base = BaseUri::from_static("https://api.example.com/v1/");
        let paths = ["/users/42", "/users/42?active=true", "//double/slash", "/"];

        for path_str in paths {
            let http_pq = HttpPathAndQuery::from_static(path_str);
            let pq = PathAndQuery::from(http_pq.clone());

            for base_opt in [Some(base.clone()), None] {
                let uri = Uri::from_parts(base_opt.clone(), Some(pq.clone()));
                // The standalone rendering of the path of the URI.
                let rendered = HttpPathAndQuery::try_from(&pq).expect("valid standalone path");

                let expected = http::Uri::try_from(uri.clone()).expect("try_from should succeed");
                let reused = uri.to_http_uri(Some(&rendered)).expect("reuse should succeed");

                assert_eq!(reused, expected, "mismatch for base {base_opt:?} + path {path_str:?}");
            }
        }

        // Base-only (no path) and empty URIs must also match.
        let base_only = Uri::from_parts(Some(base), None);
        assert_eq!(base_only.to_http_uri(None).unwrap(), http::Uri::try_from(base_only).unwrap());

        let empty = Uri::from_parts(None, None);
        assert_eq!(empty.to_http_uri(None).unwrap(), http::Uri::try_from(empty).unwrap());
    }

    #[test]
    fn to_http_uri_rejects_presence_mismatch() {
        use ohno::Labeled;

        let rendered = HttpPathAndQuery::from_static("/users/42");

        // URI has a path but no rendering supplied: would silently drop the path.
        let with_path = Uri::from_parts(
            BaseUri::from_static("https://api.example.com"),
            PathAndQuery::from_static("/users/42"),
        );
        let err = with_path.to_http_uri(None).unwrap_err();
        assert_eq!(err.label(), "uri_invalid", "unexpected error: {err}");

        // URI has no path but a rendering supplied: would splice in a stray path.
        let without_path = Uri::from_parts(BaseUri::from_static("https://api.example.com"), None);
        let err = without_path.to_http_uri(Some(&rendered)).unwrap_err();
        assert_eq!(err.label(), "uri_invalid", "unexpected error: {err}");
    }

    #[test]
    fn from_parts_and_into_parts_round_trip() {
        let base = BaseUri::from_static("http://example.com");
        let path = PathAndQuery::from(HttpPathAndQuery::from_static("/path?query=1"));
        let uri = Uri::from_parts(base.clone(), path);

        let (got_base, got_path) = uri.clone().into_parts();
        assert_eq!(got_base, Some(base));
        assert!(got_path.is_some());
        assert_eq!(uri.to_string().declassify_ref(), "http://example.com/path?query=1");

        // Both arguments are optional.
        let empty = Uri::from_parts(None, None);
        let (b, p) = empty.into_parts();
        assert!(b.is_none());
        assert!(p.is_none());
    }

    #[test]
    fn test_uri_try_from_str() {
        let uri_str = "https://example.com/path?query=1";
        let uri = Uri::try_from(uri_str).unwrap();
        assert_eq!(uri.to_string().declassify_ref(), uri_str);
    }

    #[test]
    fn test_uri_try_from_string() {
        let uri_str = String::from("https://example.com/path?query=1");
        let uri: Uri = Uri::try_from(uri_str.clone()).unwrap();
        assert_eq!(uri.to_string().declassify_into(), uri_str);
    }

    #[test]
    fn test_uri_from_http_uri() {
        let uri_str = "https://example.com/path?query=1";
        let http_uri = http::Uri::from_static(uri_str);
        let uri: Uri = http_uri.clone().try_into().expect("Failed to convert http::Uri to Uri");
        assert_eq!(uri.to_string().declassify_ref(), uri_str);

        let target_hyper_uri: http::Uri = uri.try_into().expect("Failed to convert Uri to http::Uri");
        assert_eq!(target_hyper_uri, http_uri);
    }

    #[test]
    fn test_uri_into_http_uri() {
        let base_uri = BaseUri::from_static("https://example.com/");
        let path_with_slash = HttpPathAndQuery::from_static("/path?query=1");

        let uri: Uri = Uri::default().with_base(base_uri).with_path_and_query(path_with_slash.clone());
        let http_uri: http::Uri = uri.try_into().expect("Failed to convert Uri to http::Uri");
        assert_eq!(http_uri.to_string(), "https://example.com/path?query=1");

        let base_uri = BaseUri::from_static("https://example.com/foo/");
        let uri: Uri = Uri::default().with_base(base_uri).with_path_and_query(path_with_slash);
        let http_uri: http::Uri = uri.try_into().expect("Failed to convert Uri to http::Uri");
        assert_eq!(
            http_uri.to_string(),
            "https://example.com/foo/path?query=1",
            "prefix works correctly with trailing slash"
        );
    }

    #[test]
    fn test_authority_only_uri_from_str() {
        let uri_str = "https://example.com/";
        let uri: Uri = uri_str.parse().unwrap();
        assert_eq!(
            HttpPathAndQuery::try_from(uri.clone()).ok(),
            Some(HttpPathAndQuery::from_static("/"))
        );
        assert_eq!(&uri.to_string().declassify_ref(), &uri_str);
    }

    #[test]
    fn test_path_only_uri() {
        let uri_str = "/path/to/resource";
        let uri: Uri = uri_str.parse().unwrap();
        assert!(uri.base_uri.is_none());
        assert_eq!(uri.to_string().declassify_ref(), uri_str);
    }

    #[test]
    fn uri_compare() {
        let uri1 = Uri::from_str("https://example.com/path?query=1").unwrap();
        let uri2 = Uri::from_str("https://example.com/path?query=1").unwrap();
        let uri3 = Uri::from_str("https://example.com/otherpath?query=2").unwrap();
        let uri4 = Uri::from_str("https://www.example.com/otherpath?query=2").unwrap();

        assert_eq!(uri1.to_string(), uri2.to_string());
        assert_ne!(uri1.to_string(), uri3.to_string());
        assert_ne!(uri4.to_string(), uri3.to_string());
    }

    #[test]
    fn test_display_uri() {
        let uri = Uri::from_str("https://example.com/path?query=1").unwrap();
        assert_eq!(uri.to_string().declassify_ref(), "https://example.com/path?query=1");
    }

    #[test]
    fn test_debug_uri() {
        let uri = Uri::from_str("https://example.com/path?query=1").unwrap();
        assert_eq!(
            format!("{uri:?}"),
            r#"Uri { base_uri: BaseUri { origin: Origin { scheme: "https", authority: example.com }, path: BasePath { inner: / } }, path_and_query: Some(PathAndQuery) }"#
        );
    }

    #[test]
    fn redact_path_uri() {
        let insensitive_paq = |paq: &'static str| PathAndQuery::from_static(paq);

        let redaction_engine = RedactionEngine::builder().build();
        let paq_with_trailing_slash = insensitive_paq("/sensitive/path?query=secret");
        let base_uri = BaseUri::from_static("https://example.com/api/v1/");

        let redacted_uri = Uri::default()
            .with_base(base_uri)
            .with_path_and_query(paq_with_trailing_slash.clone())
            .to_redacted_string(&redaction_engine);
        assert_eq!(
            redacted_uri, "https://example.com/api/v1/",
            "redaction should erase the entire path and query and avoid double slashes"
        );

        let redacted_uri = Uri::default()
            .with_path_and_query(paq_with_trailing_slash)
            .to_redacted_string(&redaction_engine);
        assert_eq!(redacted_uri, "");
    }

    #[test]
    fn test_redacted_debug_uri() {
        let insensitive_paq = |paq: &'static str| PathAndQuery::from_static(paq);

        let redaction_engine = RedactionEngine::builder().build();

        // Test with base URI and path and query
        let base_uri = BaseUri::from_static("https://example.com/api/v1/");
        let paq = insensitive_paq("/sensitive/path?query=secret");
        let uri = Uri::default().with_base(base_uri.clone()).with_path_and_query(paq);

        let mut redacted_debug = String::new();
        redaction_engine.redacted_debug(&uri, &mut redacted_debug).unwrap();
        assert_eq!(
            redacted_debug, "https://example.com/api/v1/",
            "RedactedDebug should erase the path and query"
        );

        // Test with path and query only (no base URI)
        let paq_only = insensitive_paq("/sensitive/path");
        let uri_no_base = Uri::default().with_path_and_query(paq_only);

        let mut redacted_debug = String::new();
        redaction_engine.redacted_debug(&uri_no_base, &mut redacted_debug).unwrap();
        assert_eq!(redacted_debug, "", "RedactedDebug should erase path-only URI");

        // Test with base URI only (no path and query)
        let uri_base_only = Uri::default().with_base(base_uri);

        let mut redacted_debug = String::new();
        redaction_engine.redacted_debug(&uri_base_only, &mut redacted_debug).unwrap();
        assert_eq!(
            redacted_debug, "https://example.com/api/v1/",
            "RedactedDebug should show base URI when no path and query is present"
        );

        // Test empty URI
        let empty_uri = Uri::default();
        let mut redacted_debug = String::new();
        redaction_engine.redacted_debug(&empty_uri, &mut redacted_debug).unwrap();
        assert_eq!(redacted_debug, "", "RedactedDebug should return empty string for empty URI");
    }

    #[test]
    fn try_into_http_uri() {
        let uri = Uri::from_str("https://example.com/path?query=1").unwrap();
        let http_uri = http::Uri::try_from(uri).unwrap();
        assert_eq!(http_uri.to_string(), "https://example.com/path?query=1");
    }

    #[test]
    fn test_try_from_uri_to_http_uri_base_only() {
        // Test match arm: (Some(base_uri), None)
        let base_uri = BaseUri::from_static("https://example.com/api/");
        let uri = Uri::default().with_base(base_uri);

        let http_uri: http::Uri = uri.try_into().unwrap();
        assert_eq!(http_uri.to_string(), "https://example.com/api/");
    }

    #[test]
    fn test_try_from_uri_to_http_uri_path_only() {
        // Test match arm: (None, Some(pq))
        let path = HttpPathAndQuery::from_static("/path?query=value");
        let uri = Uri::default().with_path_and_query(path);

        let http_uri: http::Uri = uri.try_into().unwrap();
        assert_eq!(http_uri.to_string(), "/path?query=value");
    }

    #[test]
    fn test_try_from_uri_to_path_success_paq() {
        // Test successful conversion when URI has path and query
        let path = HttpPathAndQuery::from_static("/success/path");
        let uri = Uri::default().with_path_and_query(path);

        let paq: HttpPathAndQuery = uri.try_into().unwrap();
        assert_eq!(paq.to_string(), "/success/path");
    }

    #[test]
    fn test_try_from_uri_to_path_error_paq() {
        // Test error case when URI has no path and query
        let uri = Uri::default().with_base(BaseUri::from_static("https://example.com/"));

        let result: Result<HttpPathAndQuery, UriError> = uri.try_into();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("does not have a path and query component"));
    }

    #[test]
    fn test_uri_with_base_uri_only_to_string() {
        // Test None branch (line 126) in to_string() method
        let base_uri = BaseUri::from_static("https://example.com/api/");
        let uri = Uri::default().with_base(base_uri);

        let uri_string = uri.to_string();
        assert_eq!(uri_string.declassify_ref(), "https://example.com/api/");
    }

    #[test]
    fn test_uri_with_base_uri_only_redacted_display() {
        // Test None branch (line 166) in RedactedDisplay::fmt() method
        let base_uri = BaseUri::from_static("https://example.com/api/v1/");
        let uri = Uri::default().with_base(base_uri);

        let redaction_engine = RedactionEngine::builder().build();
        let redacted = uri.to_redacted_string(&redaction_engine);

        assert_eq!(redacted, "https://example.com/api/v1/");
    }

    #[test]
    fn try_from_http_uri_rejects_scheme_less_authority() {
        use ohno::ErrorExt;

        for input in ["example.com", "example.com:65536", "alice:secret@example.com"] {
            let http_uri: http::Uri = input.parse().unwrap();
            let err = Uri::try_from(http_uri).unwrap_err();
            assert_eq!(err.message(), "URI authority requires a scheme", "unexpected error for {input}");
        }
    }
}

#[cfg(test)]
mod serde_tests {
    use super::Uri;

    #[test]
    fn deserialize_full_uri() {
        let uri: Uri = serde_json::from_str(r#""https://example.com/path?query=1""#).unwrap();
        assert_eq!(uri.to_string().declassify_ref(), "https://example.com/path?query=1");
    }

    #[test]
    fn deserialize_path_only_uri() {
        let uri: Uri = serde_json::from_str(r#""/path?query=1""#).unwrap();
        assert_eq!(uri.to_string().declassify_ref(), "/path?query=1");
    }

    #[test]
    fn deserialize_rejects_invalid_uri() {
        serde_json::from_str::<Uri>(r#""http://[::1:invalid""#).unwrap_err();
    }

    #[test]
    fn deserialize_error_does_not_leak_input() {
        // The privacy posture relies on `UriError` never echoing the raw input.
        // Guard that invariant: a distinctive invalid host must not appear in the
        // serde error message.
        let err = serde_json::from_str::<Uri>(r#""http://[::SECRETHOST_invalid""#).unwrap_err();
        assert!(
            !err.to_string().contains("SECRETHOST"),
            "deserialize error must not leak the raw input"
        );
    }

    #[test]
    fn uri_does_not_implement_serialize() {
        // The deserialize-only posture is intentional: serializing back out would
        // defeat the redaction guarantee on this privacy-classified type.
        static_assertions::assert_not_impl_any!(Uri: serde::Serialize);
    }
}
