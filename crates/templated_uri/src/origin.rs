// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::{self, Debug, Display, Formatter};

use data_privacy::{RedactedDebug, RedactedDisplay, Redactor};
use http::uri::{Authority, Scheme};

use crate::UriError;

/// Default TCP port for the `http` scheme as defined by [RFC 9110, section 4.2.1](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.1).
pub(crate) const HTTP_DEFAULT_PORT: u16 = 80;
/// Default TCP port for the `https` scheme as defined by [RFC 9110, section 4.2.2](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.2).
pub(crate) const HTTPS_DEFAULT_PORT: u16 = 443;

/// Scheme and authority components of a URI.
///
/// Use [`Origin`] when you need the base parts of a URI without the path,
/// query, or fragment components.
///
/// `Origin` accepts any valid URI scheme
/// ([RFC 3986, section 3.1](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.1)).
/// An origin consists of a scheme, a non-empty host, and an optional `u16`
/// decimal port without userinfo (`@`)
/// ([RFC 3986, section 3.2.2](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2.2),
/// [RFC 3986, section 3.2.3](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2.3),
/// [RFC 6454, section 4](https://www.rfc-editor.org/rfc/rfc6454.html#section-4),
/// [RFC 9110, section 4.2.1](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.1),
/// [RFC 9110, section 4.2.4](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.4),
/// and [RFC 9293, section 3.1](https://www.rfc-editor.org/rfc/rfc9293.html#section-3.1)).
/// An empty port after a trailing colon (such as `https://example.com:`) is
/// accepted and stripped
/// ([RFC 3986, section 6.2.3](https://www.rfc-editor.org/rfc/rfc3986.html#section-6.2.3)
/// and [RFC 9110, section 4.2.3](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.3)).
/// The port accessor reports only an explicit port. Default ports are not
/// inferred from the scheme.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Origin {
    /// The URI scheme (for example HTTP or HTTPS).
    scheme: Scheme,
    /// The validated authority component (non-empty host and optional `u16` port).
    authority: Authority,
}

impl Origin {
    /// Creates a new `Origin` by parsing a static string.
    ///
    /// # Panics
    ///
    /// Panics if the string is not a valid origin, such as when the scheme is
    /// missing, the authority contains userinfo (`@`), or the port is invalid.
    /// Use this constructor with compile-time constants. Use
    /// [`Origin::from_str`](std::str::FromStr::from_str) for fallible parsing.
    ///
    /// # Examples
    ///
    /// ```
    /// # use templated_uri::Origin;
    /// let origin = Origin::from_static("https://example.com:8443");
    /// assert_eq!(origin.scheme().as_str(), "https");
    /// assert_eq!(origin.authority().as_str(), "example.com:8443");
    /// ```
    #[must_use]
    #[expect(clippy::expect_used, reason = "from_static is documented to panic on invalid input")]
    pub fn from_static(s: &'static str) -> Self {
        s.parse().expect("invalid origin passed to Origin::from_static")
    }

    /// Creates a new `Origin` from values convertible into a [`Scheme`] and [`Authority`].
    ///
    /// The scheme must follow
    /// [RFC 3986, section 3.1](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.1).
    /// The authority must not contain URI delimiters (`/`, `?`, `#`) or
    /// trailing characters after the host other than an optional `:` port
    /// ([RFC 3986, section 3.2](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2)),
    /// and must contain a non-empty host without stray brackets
    /// ([RFC 3986, section 3.2.2](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2.2)
    /// and [RFC 9110, section 4.2.1](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.1)).
    /// The port is optional and must be a `u16` decimal number
    /// ([RFC 3986, section 3.2.3](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2.3)
    /// and [RFC 9293, section 3.1](https://www.rfc-editor.org/rfc/rfc9293.html#section-3.1)).
    /// Userinfo (`@`) is rejected
    /// ([RFC 3986, section 3.2.1](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.2.1),
    /// [RFC 6454, section 4](https://www.rfc-editor.org/rfc/rfc6454.html#section-4),
    /// and [RFC 9110, section 4.2.4](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.4)).
    /// A trailing colon with an empty port is removed
    /// ([RFC 3986, section 6.2.3](https://www.rfc-editor.org/rfc/rfc3986.html#section-6.2.3)
    /// and [RFC 9110, section 4.2.3](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.3)).
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if either conversion fails, if the scheme is
    /// invalid, if the authority contains userinfo, URI delimiters, or
    /// malformed brackets, if the host is empty, or if the port is not a valid
    /// `u16` decimal number.
    pub fn try_from_parts(
        scheme: impl TryInto<Scheme, Error: Into<http::Error>>,
        authority: impl TryInto<Authority, Error: Into<http::Error>>,
    ) -> Result<Self, UriError> {
        let scheme = scheme.try_into().map_err(|e| UriError::from(e.into()))?;
        let authority = authority.try_into().map_err(|e| UriError::from(e.into()))?;
        validate_scheme(&scheme)?;
        validate_authority(&authority)?;
        let authority = remove_empty_port(authority);
        Ok(Self { scheme, authority })
    }

    /// Returns a reference to the scheme.
    #[must_use]
    pub const fn scheme(&self) -> &Scheme {
        &self.scheme
    }

    /// Returns a reference to the authority.
    #[must_use]
    pub const fn authority(&self) -> &Authority {
        &self.authority
    }

    /// Consumes the origin and returns the scheme and authority.
    #[must_use]
    pub fn into_parts(self) -> (Scheme, Authority) {
        (self.scheme, self.authority)
    }

    /// Returns the explicit port of this origin, if any.
    ///
    /// Returns the explicit port from the authority when present, or `None` when
    /// the authority does not specify a port. Default ports are not inferred from
    /// the scheme; use [`Origin::effective_port`] for that.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        self.authority.port_u16()
    }

    /// Returns the effective port of this origin, falling back to well-known
    /// scheme defaults when no explicit port is present.
    ///
    /// Returns the explicit port from the authority when present. Otherwise,
    /// returns the IANA-registered default port for the scheme:
    ///
    /// - `80` for `http`
    /// - `443` for `https`
    ///
    /// Returns `None` when no explicit port is present and the scheme has no
    /// well-known default known to this crate.
    ///
    /// # Examples
    ///
    /// ```
    /// # use templated_uri::Origin;
    /// // Explicit port is returned as-is.
    /// let origin = Origin::from_static("https://example.com:8443");
    /// assert_eq!(origin.effective_port(), Some(8443));
    ///
    /// // HTTPS default is used when no port is specified.
    /// let origin = Origin::from_static("https://example.com");
    /// assert_eq!(origin.effective_port(), Some(443));
    ///
    /// // HTTP default is used when no port is specified.
    /// let origin = Origin::from_static("http://example.com");
    /// assert_eq!(origin.effective_port(), Some(80));
    /// ```
    #[must_use]
    pub fn effective_port(&self) -> Option<u16> {
        if let Some(port) = self.authority.port_u16() {
            return Some(port);
        }

        match self.scheme.as_str() {
            s if s == Scheme::HTTP.as_str() => Some(HTTP_DEFAULT_PORT),
            s if s == Scheme::HTTPS.as_str() => Some(HTTPS_DEFAULT_PORT),
            _ => None,
        }
    }

    /// Returns the effective port of this origin, or an error when it cannot
    /// be determined.
    ///
    /// Behaves like [`Origin::effective_port`], but returns a [`UriError`]
    /// instead of `None` when no explicit port is present and the scheme has
    /// no well-known default known to this crate.
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] when the authority does not specify a port and
    /// the scheme is not one of the schemes with a default port known to this
    /// crate (`http`, `https`).
    ///
    /// # Examples
    ///
    /// ```
    /// # use templated_uri::Origin;
    /// let origin = Origin::from_static("https://example.com:8443");
    /// assert_eq!(origin.try_effective_port().unwrap(), 8443);
    ///
    /// let origin = Origin::from_static("https://example.com");
    /// assert_eq!(origin.try_effective_port().unwrap(), 443);
    ///
    /// let origin = Origin::from_static("http://example.com");
    /// assert_eq!(origin.try_effective_port().unwrap(), 80);
    /// ```
    pub fn try_effective_port(&self) -> Result<u16, UriError> {
        self.effective_port().ok_or_else(|| {
            UriError::invalid_uri(format!(
                "no explicit port and no known default port for scheme '{}'",
                self.scheme.as_str()
            ))
        })
    }

    /// Set port for this `Origin` instance.
    ///
    /// # Examples
    ///
    /// ```
    /// # use templated_uri::Origin;
    /// let origin = Origin::from_static("https://example.com");
    /// let origin_with_port = origin.with_port(8443);
    /// assert_eq!(origin_with_port.port(), Some(8443));
    /// assert_eq!(format!("{}", origin_with_port), "https://example.com:8443");
    /// ```
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "host comes from a valid Authority and u16 always formats as a valid port, so the resulting authority is always parseable"
    )]
    #[expect(clippy::missing_panics_doc, reason = "the documented expect is unreachable")]
    pub fn with_port(self, port: u16) -> Self {
        let host = self.authority.host();
        let authority = format!("{host}:{port}")
            .parse::<Authority>()
            .expect("host originated from a valid Authority and u16 is always a valid port");
        Self {
            scheme: self.scheme,
            authority,
        }
    }

    /// Checks if this origin uses the HTTPS scheme.
    ///
    /// This method returns `true` if the scheme is HTTPS, `false` otherwise.
    /// For more details, see [`BaseUri::is_https`](crate::BaseUri::is_https).
    pub fn is_https(&self) -> bool {
        self.scheme == Scheme::HTTPS
    }
}

/// Validates that a [`Scheme`] conforms to
/// [RFC 3986, section 3.1](https://www.rfc-editor.org/rfc/rfc3986.html#section-3.1).
fn validate_scheme(scheme: &Scheme) -> Result<(), UriError> {
    let bytes = scheme.as_str().as_bytes();
    // RFC 3986, section 3.1: `scheme = ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`
    // requires at least one leading ASCII letter.
    let Some((&first, rest)) = bytes.split_first() else {
        return Err(UriError::invalid_uri("URI scheme must not be empty"));
    };
    // RFC 3986, section 3.1: the first byte must be ASCII `ALPHA`, and remaining
    // bytes must be `ALPHA`, `DIGIT`, `+`, `-`, or `.` (`http` allows `~` and
    // non-letter prefixes).
    if !first.is_ascii_alphabetic() || !rest.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        return Err(UriError::invalid_uri("URI scheme is invalid"));
    }

    Ok(())
}

/// Validates that an [`Authority`] contains a non-empty host, an optional `u16`
/// decimal port, and no userinfo.
fn validate_authority(authority: &Authority) -> Result<(), UriError> {
    let raw = authority.as_str();
    // RFC 6454, section 4 defines an origin as `(scheme, host, port)` without
    // userinfo; RFC 9110, section 4.2.4 forbids HTTP/HTTPS userinfo; RFC 3986,
    // section 3.2.1 deprecates `user:password` credentials in URIs.
    if raw.contains('@') {
        return Err(UriError::invalid_uri("URI authority must not contain userinfo"));
    }
    // RFC 3986, section 3.2 terminates an authority at `/`, `?`, or `#`.
    // `Authority::from_static` in `http` stops scanning at those delimiters
    // without rejecting trailing bytes, so reject them explicitly.
    if raw.contains(['/', '?', '#']) {
        return Err(UriError::invalid_uri("URI authority is malformed"));
    }

    let host = authority.host();
    // RFC 9110, sections 4.2.1 and 4.2.2 require a non-empty host; RFC 3986,
    // section 3.2.2 requires `IP-literal` brackets to enclose an address.
    if host.is_empty() || host == "[]" {
        return Err(UriError::invalid_uri("URI authority must contain a host"));
    }
    // RFC 3986, section 3.2.2 forbids `[` and `]` outside an `IP-literal`
    // host that begins with `[`.
    if !host.starts_with('[') && host.contains('[') {
        return Err(UriError::invalid_uri("URI authority contains malformed brackets"));
    }

    // `raw` has no `@`, so `authority.host()` is always a prefix of `raw`.
    let suffix = &raw[host.len()..];
    if suffix.is_empty() {
        return Ok(());
    }

    // RFC 3986, section 3.2: only `":" port` can follow `host` in an authority.
    let Some(port_str) = suffix.strip_prefix(':') else {
        return Err(UriError::invalid_uri("URI authority is malformed"));
    };
    // RFC 3986, section 3.2.3 (`port = *DIGIT`) and RFC 9110, section 4.2.3
    // allow an empty port; `remove_empty_port` strips the trailing colon.
    if port_str.is_empty() {
        return Ok(());
    }
    // RFC 3986, section 3.2.3: `port = *DIGIT` permits ASCII digits only
    // (rejects signs such as `+443` that Rust `u16::from_str` accepts).
    if !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UriError::invalid_uri("URI authority port must contain only ASCII digits"));
    }
    // RFC 9293, section 3.1 (and RFC 9110, sections 4.2.1 and 4.2.2): TCP
    // ports are 16-bit unsigned integers (`0..=65535`).
    if port_str.parse::<u16>().is_err() {
        return Err(UriError::invalid_uri("URI authority port is out of range"));
    }

    Ok(())
}

/// Removes a trailing colon left by an empty port
/// ([RFC 3986, section 6.2.3](https://www.rfc-editor.org/rfc/rfc3986.html#section-6.2.3)
/// and [RFC 9110, section 4.2.3](https://www.rfc-editor.org/rfc/rfc9110.html#section-4.2.3)).
///
/// The input must already satisfy [`validate_authority`].
#[expect(
    clippy::expect_used,
    reason = "host comes from a validated Authority without userinfo, URI delimiters, or stray brackets, so parsing it back into Authority never fails"
)]
fn remove_empty_port(authority: Authority) -> Authority {
    match authority.as_str().strip_suffix(':') {
        Some(host) => host
            .parse::<Authority>()
            .expect("validated non-empty host without trailing colon is always a valid Authority"),
        None => authority,
    }
}

impl std::str::FromStr for Origin {
    type Err = UriError;

    /// Parses an `Origin` from a string in the form `scheme://authority`.
    ///
    /// # Errors
    ///
    /// Returns a [`UriError`] if the string is not a valid origin, such as when
    /// the scheme is missing, the authority contains userinfo (`@`), or the
    /// port is invalid.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let uri: http::Uri = s.parse().map_err(UriError::from)?;
        let scheme = uri.scheme().ok_or_else(|| UriError::invalid_uri("missing scheme"))?.clone();
        // #[gamma::skip(try.propagate_to_unwrap, literal.str_to_empty, literal.str_to_xyzzy, tag = "equivalent", reason = "A successfully parsed http::Uri with a scheme must also have an authority; the preceding scheme check excludes relative forms.")]
        let authority = uri.authority().ok_or_else(|| UriError::invalid_uri("missing authority"))?.clone();
        Self::try_from_parts(scheme, authority)
    }
}

#[cfg(any(test, feature = "serde"))]
impl serde::Serialize for Origin {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(any(test, feature = "serde"))]
impl<'de> serde::Deserialize<'de> for Origin {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl Display for Origin {
    /// Formats the `Origin` as a string in the form `scheme://authority`.
    ///
    /// Default ports (80 for HTTP, 443 for HTTPS) are omitted from the display string.
    /// Custom ports are included when present.
    ///
    /// # Examples
    ///
    /// ```
    /// # use templated_uri::Origin;
    /// let origin = Origin::from_static("https://example.com:443");
    /// assert_eq!(format!("{}", origin), "https://example.com");
    ///
    /// let custom_port = Origin::from_static("https://example.com:8443");
    /// assert_eq!(format!("{}", custom_port), "https://example.com:8443");
    /// ```
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}://", self.scheme)?;

        match (self.scheme.as_str(), self.authority.port_u16()) {
            (s, Some(HTTP_DEFAULT_PORT)) if s == Scheme::HTTP.as_str() => write!(f, "{}", self.authority.host()),
            (s, Some(HTTPS_DEFAULT_PORT)) if s == Scheme::HTTPS.as_str() => write!(f, "{}", self.authority.host()),
            _ => write!(f, "{}", self.authority),
        }
    }
}

impl RedactedDisplay for Origin {
    fn fmt(&self, _redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        // An origin is static configuration rather than request data, so it is
        // rendered unredacted, consistently with how `Uri` formats its base components.
        Display::fmt(self, f)
    }
}

impl RedactedDebug for Origin {
    fn fmt(&self, _redactor: &dyn Redactor, f: &mut Formatter<'_>) -> fmt::Result {
        Debug::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    mod redaction {
        use data_privacy::{RedactedToString, RedactionEngine};

        use super::*;

        #[test]
        fn redacted_display_matches_display() {
            let engine = RedactionEngine::builder().build();
            let origin = Origin::from_static("https://example.com");

            // An origin carries no request data, so redaction is a no-op and renders
            // identically to `Display`, consistently with the `Uri` redaction impl.
            assert_eq!(origin.to_redacted_string(&engine), origin.to_string());
            assert_eq!(origin.to_redacted_string(&engine), "https://example.com");
        }

        #[test]
        fn redacted_display_with_custom_port() {
            let engine = RedactionEngine::builder().build();
            let origin = Origin::from_static("https://example.com:8443");
            assert_eq!(origin.to_redacted_string(&engine), "https://example.com:8443");
        }

        #[test]
        fn redacted_debug_matches_debug() {
            let engine = RedactionEngine::builder().build();
            let origin = Origin::from_static("https://example.com");

            let mut redacted = String::new();
            engine.redacted_debug(&origin, &mut redacted).unwrap();
            assert_eq!(redacted, format!("{origin:?}"));
        }
    }

    #[test]
    fn test_port() {
        let origin_implicit_http = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin_implicit_http.port(), None);

        let origin_implicit_https = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin_implicit_https.port(), None);

        let origin_explicit = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com:8080")).unwrap();
        assert_eq!(origin_explicit.port(), Some(8080));

        let origin_explicit = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:8443")).unwrap();
        assert_eq!(origin_explicit.port(), Some(8443));
    }

    #[test]
    fn test_port_other_scheme() {
        // Without an explicit port, no port is reported regardless of the scheme.
        let origin_no_port = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com")).unwrap();
        assert_eq!(origin_no_port.port(), None);

        // An explicit port is always reported regardless of the scheme.
        let origin_with_port = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com:21")).unwrap();
        assert_eq!(origin_with_port.port(), Some(21));
    }

    #[test]
    fn test_effective_port() {
        // Explicit ports are returned verbatim.
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com:8080")).unwrap();
        assert_eq!(origin.effective_port(), Some(8080));

        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:8443")).unwrap();
        assert_eq!(origin.effective_port(), Some(8443));

        // Well-known defaults are inferred from the scheme when no port is set.
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin.effective_port(), Some(HTTP_DEFAULT_PORT));

        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin.effective_port(), Some(HTTPS_DEFAULT_PORT));

        // Unknown schemes without an explicit port have no inferred default.
        let origin = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com")).unwrap();
        assert_eq!(origin.effective_port(), None);

        // Unknown schemes still surface an explicit port.
        let origin = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com:21")).unwrap();
        assert_eq!(origin.effective_port(), Some(21));
    }

    #[test]
    fn test_try_effective_port() {
        // Explicit ports are returned verbatim.
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com:8080")).unwrap();
        assert_eq!(origin.try_effective_port().unwrap(), 8080);

        // Well-known defaults are inferred from the scheme when no port is set.
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin.try_effective_port().unwrap(), HTTP_DEFAULT_PORT);

        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin.try_effective_port().unwrap(), HTTPS_DEFAULT_PORT);

        // Unknown schemes without an explicit port return an error.
        let origin = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com")).unwrap();
        let err = origin
            .try_effective_port()
            .expect_err("expected error for unknown scheme without explicit port");
        assert!(err.to_string().contains("ftp"), "unexpected error message: {err}");

        // Unknown schemes still surface an explicit port.
        let origin = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com:21")).unwrap();
        assert_eq!(origin.try_effective_port().unwrap(), 21);
    }

    #[test]
    fn test_origin_display() {
        // Default ports omitted
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com")).unwrap();
        assert_eq!(format!("{origin}"), "http://example.com");

        // Explicit HTTP default port is also omitted
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com:80")).unwrap();
        assert_eq!(format!("{origin}"), "http://example.com");

        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:443")).unwrap();
        assert_eq!(format!("{origin}"), "https://example.com");

        // Custom ports included
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:8443")).unwrap();
        assert_eq!(format!("{origin}"), "https://example.com:8443");

        // IPv6 with custom port
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("[::1]:8443")).unwrap();
        assert_eq!(format!("{origin}"), "https://[::1]:8443");

        // IPv6 with explicit default HTTPS port: brackets preserved, port stripped.
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("[2001:db8::1]:443")).unwrap();
        assert_eq!(format!("{origin}"), "https://[2001:db8::1]");

        // IPv6 with explicit default HTTP port: brackets preserved, port stripped.
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("[::1]:80")).unwrap();
        assert_eq!(format!("{origin}"), "http://[::1]");

        // IPv6 without an explicit port.
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("[::1]")).unwrap();
        assert_eq!(format!("{origin}"), "https://[::1]");

        // Other schemes round-trip the authority verbatim.
        let origin = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com:21")).unwrap();
        assert_eq!(format!("{origin}"), "ftp://example.com:21");
    }

    #[test]
    fn test_scheme_accessor() {
        let origin_http = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin_http.scheme().as_str(), "http");

        let origin_https = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:8443")).unwrap();
        assert_eq!(origin_https.scheme().as_str(), "https");
    }

    #[test]
    fn test_authority_accessor() {
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:8443")).unwrap();
        assert_eq!(origin.authority().as_str(), "example.com:8443");

        let origin_no_port = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin_no_port.authority().as_str(), "example.com");

        let origin_ipv6 = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("[::1]:8080")).unwrap();
        assert_eq!(origin_ipv6.authority().as_str(), "[::1]:8080");
    }

    #[test]
    fn test_into_parts() {
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:8443")).unwrap();
        let (scheme, authority) = origin.into_parts();

        assert_eq!(scheme.as_str(), "https");
        assert_eq!(authority.as_str(), "example.com:8443");
    }

    #[test]
    fn test_with_port() {
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com")).unwrap();
        let with_port = origin.with_port(8443);
        assert_eq!(with_port.port(), Some(8443));
        assert_eq!(format!("{with_port}"), "https://example.com:8443");
    }

    #[test]
    fn test_with_port_ipv6() {
        // Replacing the port on an IPv6 origin must preserve the brackets.
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("[2001:db8::1]:8080")).unwrap();
        let with_port = origin.with_port(9090);
        assert_eq!(with_port.authority().as_str(), "[2001:db8::1]:9090");
        assert_eq!(with_port.port(), Some(9090));
        assert_eq!(format!("{with_port}"), "https://[2001:db8::1]:9090");

        // Adding a port to a bracketed IPv6 authority that had none.
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("[::1]")).unwrap();
        let with_port = origin.with_port(8443);
        assert_eq!(with_port.authority().as_str(), "[::1]:8443");
        assert_eq!(format!("{with_port}"), "https://[::1]:8443");
    }

    #[test]
    fn try_from_parts_valid() {
        // Exercises both `TryInto<Scheme>` and `TryInto<Authority>` via `&str`.
        let origin = Origin::try_from_parts("https", "example.com:8443").unwrap();
        assert_eq!(origin.scheme().as_str(), "https");
        assert_eq!(origin.authority().as_str(), "example.com:8443");

        // Pre-typed values also work.
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com")).unwrap();
        assert_eq!(origin.scheme(), &Scheme::HTTP);
        assert_eq!(origin.authority().as_str(), "example.com");
    }

    #[test]
    fn try_from_parts_invalid_scheme() {
        Origin::try_from_parts("not a scheme", "example.com").unwrap_err();
    }

    #[test]
    fn try_from_parts_invalid_authority() {
        Origin::try_from_parts("https", "not a host").unwrap_err();
    }

    #[test]
    fn try_from_parts_rejects_userinfo() {
        use ohno::ErrorExt;

        for authority in [
            "user:secret@example.com",
            "user@example.com",
            "@example.com",
            "user:secret@[::1]:8443",
        ] {
            let err = Origin::try_from_parts("https", authority).unwrap_err();
            assert_eq!(
                err.message(),
                "URI authority must not contain userinfo",
                "unexpected error for {authority}"
            );
        }

        // Non-HTTP schemes reject userinfo too.
        let err = Origin::try_from_parts("ftp", "user:secret@example.com:21").unwrap_err();
        assert_eq!(err.message(), "URI authority must not contain userinfo");
    }

    #[test]
    fn try_from_parts_rejects_malformed_hosts() {
        use ohno::ErrorExt;

        for (authority, expected_message) in [
            (":8080", "URI authority must contain a host"),
            (":", "URI authority must contain a host"),
            ("[]", "URI authority must contain a host"),
            ("[]:8080", "URI authority must contain a host"),
            ("foo[bar]", "URI authority contains malformed brackets"),
            ("foo[::1]", "URI authority contains malformed brackets"),
            ("[::1]junk", "URI authority is malformed"),
        ] {
            let err = Origin::try_from_parts("https", authority).unwrap_err();
            assert_eq!(err.message(), expected_message, "unexpected error for {authority}");
        }
    }

    #[test]
    fn try_from_parts_rejects_authority_delimiters() {
        use ohno::ErrorExt;

        for authority in [
            Authority::from_static("example.com/"),
            Authority::from_static("example.com/:"),
            Authority::from_static("example.com/path"),
            Authority::from_static("example.com/evil\r\nHeader"),
            Authority::from_static("example.com?q=1"),
            Authority::from_static("example.com?:"),
            Authority::from_static("example.com#frag"),
            Authority::from_static("example.com#:"),
            Authority::from_static("/"),
        ] {
            let err = Origin::try_from_parts(Scheme::HTTPS, authority.clone()).unwrap_err();
            assert_eq!(err.message(), "URI authority is malformed", "unexpected error for {authority}");
        }
    }

    #[test]
    fn try_from_parts_rejects_invalid_schemes() {
        use ohno::ErrorExt;

        let empty_scheme = Scheme::try_from("").unwrap();
        let err = Origin::try_from_parts(empty_scheme, Authority::from_static("example.com")).unwrap_err();
        assert_eq!(err.message(), "URI scheme must not be empty");

        for raw_scheme in ["1http", "+http", "-http", ".http", "~http", "h~", "h0~"] {
            let scheme = Scheme::try_from(raw_scheme).unwrap();
            let err = Origin::try_from_parts(scheme, Authority::from_static("example.com")).unwrap_err();
            assert_eq!(err.message(), "URI scheme is invalid", "unexpected error for {raw_scheme}");
        }
    }

    #[test]
    fn try_from_parts_accepts_rfc3986_schemes() {
        for raw_scheme in ["http", "https", "ftp", "h1", "coap+tcp", "my-scheme", "my.scheme"] {
            let origin = Origin::try_from_parts(raw_scheme, "example.com").unwrap();
            assert_eq!(origin.scheme().as_str(), raw_scheme);
        }
    }

    #[test]
    fn try_from_parts_rejects_invalid_ports() {
        use ohno::ErrorExt;

        for (authority, expected_message) in [
            ("example.com:65536", "URI authority port is out of range"),
            ("[::1]:65536", "URI authority port is out of range"),
            ("example.com:99999999999999999999", "URI authority port is out of range"),
            ("example.com:abc", "URI authority port must contain only ASCII digits"),
            ("example.com:80a", "URI authority port must contain only ASCII digits"),
            ("example.com:-1", "URI authority port must contain only ASCII digits"),
            ("example.com:+443", "URI authority port must contain only ASCII digits"),
        ] {
            let err = Origin::try_from_parts("https", authority).unwrap_err();
            assert_eq!(err.message(), expected_message, "unexpected error for {authority}");
        }
    }

    #[test]
    fn try_from_parts_removes_empty_port() {
        for (input, expected_authority) in [
            ("example.com:", "example.com"),
            ("[::1]:", "[::1]"),
            ("[fe80::1%25eth0]:", "[fe80::1%25eth0]"),
        ] {
            let origin = Origin::try_from_parts("https", input).unwrap();
            assert_eq!(origin.authority().as_str(), expected_authority);
            assert_eq!(origin.port(), None);
            assert_eq!(origin.effective_port(), Some(HTTPS_DEFAULT_PORT));
            assert_eq!(origin, Origin::try_from_parts("https", expected_authority).unwrap());
        }
    }

    #[test]
    fn try_from_parts_accepts_port_bounds() {
        let zero = Origin::try_from_parts("https", "example.com:0").unwrap();
        assert_eq!(zero.port(), Some(0));
        assert_eq!(zero.effective_port(), Some(0));

        let max = Origin::try_from_parts("https", "example.com:65535").unwrap();
        assert_eq!(max.port(), Some(65535));
        assert_eq!(max.effective_port(), Some(65535));

        let leading_zero = Origin::try_from_parts("http", "example.com:00080").unwrap();
        assert_eq!(leading_zero.port(), Some(80));
        assert_eq!(leading_zero.effective_port(), Some(80));
    }

    #[test]
    fn from_str_valid() {
        let origin: Origin = "https://example.com:8443".parse().unwrap();
        assert_eq!(origin.scheme().as_str(), "https");
        assert_eq!(origin.authority().as_str(), "example.com:8443");
    }

    #[test]
    fn from_str_missing_scheme() {
        "example.com".parse::<Origin>().unwrap_err();
    }

    #[test]
    fn from_str_non_http_scheme() {
        // Non-HTTP schemes are accepted; only the scheme/authority shape is required.
        let origin: Origin = "ftp://example.com".parse().unwrap();
        assert_eq!(origin.scheme().as_str(), "ftp");
        assert_eq!(origin.authority().as_str(), "example.com");
        assert_eq!(origin.port(), None);
    }

    #[test]
    fn from_static_valid() {
        let origin = Origin::from_static("https://example.com:8443");
        assert_eq!(origin.scheme().as_str(), "https");
        assert_eq!(origin.authority().as_str(), "example.com:8443");
    }

    #[test]
    fn from_static_non_http_scheme() {
        // Non-HTTP schemes do not panic.
        let origin = Origin::from_static("ftp://example.com:21");
        assert_eq!(origin.scheme().as_str(), "ftp");
        assert_eq!(origin.port(), Some(21));
    }

    #[test]
    fn display_non_http_scheme_with_http_default_port_keeps_port() {
        // Catches mutation that replaces the `s == Scheme::HTTP.as_str()` match
        // guard with `true`: a non-HTTP scheme using port 80 must still display
        // the explicit port rather than being treated as HTTP.
        let origin = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com:80")).unwrap();
        assert_eq!(format!("{origin}"), "ftp://example.com:80");

        // Same idea, but ensures the HTTPS scheme with port 80 still keeps the
        // port (the first arm must not match an https scheme just because the
        // port happens to be 80).
        let origin = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:80")).unwrap();
        assert_eq!(format!("{origin}"), "https://example.com:80");
    }

    #[test]
    fn display_non_http_scheme_with_https_default_port_keeps_port() {
        // Catches mutation that replaces the `s == Scheme::HTTPS.as_str()` match
        // guard with `true`: a non-HTTPS scheme using port 443 must still display
        // the explicit port.
        let origin = Origin::try_from_parts(Scheme::from_str("ftp").unwrap(), Authority::from_static("example.com:443")).unwrap();
        assert_eq!(format!("{origin}"), "ftp://example.com:443");

        // HTTP scheme on port 443 must keep the port too.
        let origin = Origin::try_from_parts(Scheme::HTTP, Authority::from_static("example.com:443")).unwrap();
        assert_eq!(format!("{origin}"), "http://example.com:443");
    }

    #[test]
    #[should_panic(expected = "invalid origin passed to Origin::from_static")]
    fn from_static_invalid() {
        // A plain hostname without a scheme is still rejected.
        let _ = Origin::from_static("example.com");
    }

    #[cfg(any(test, feature = "serde"))]
    mod serde_tests {
        use super::*;

        #[test]
        fn origin_roundtrip() {
            let original = Origin::try_from_parts(Scheme::HTTPS, Authority::from_static("example.com:8443")).unwrap();
            let json = serde_json::to_string(&original).unwrap();
            assert_eq!(json, r#""https://example.com:8443""#);
            let deserialized: Origin = serde_json::from_str(&json).unwrap();
            assert_eq!(original, deserialized);
        }
    }
}
