// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

/// The semantic value of `Access-Control-Allow-Origin`.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{AccessControlAllowOriginKind, AccessControlAllowOriginOwned};
///
/// let origin = AccessControlAllowOriginOwned::from_origin("https://example.com")?;
/// assert!(matches!(
///     origin.kind(),
///     AccessControlAllowOriginKind::Origin(_)
/// ));
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AccessControlAllowOriginKind<'a> {
    /// The wildcard token.
    Wildcard,
    /// The opaque-origin serialization `null`, not an opaque-origin identity.
    Null,
    /// A validated serialized tuple origin.
    Origin(SerializedOriginView<'a>),
}

impl fmt::Display for AccessControlAllowOriginKind<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wildcard => f.write_str("*"),
            Self::Null => f.write_str("null"),
            Self::Origin(origin) => origin.fmt(f),
        }
    }
}

/// A scheme accepted in serialized tuple origins.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::OriginScheme;
///
/// assert_eq!(OriginScheme::Https.as_str(), "https");
/// assert_eq!(OriginScheme::Https.default_port(), 443);
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum OriginScheme {
    /// File Transfer Protocol.
    Ftp,
    /// HTTP.
    Http,
    /// HTTP over TLS.
    Https,
    /// WebSocket.
    Ws,
    /// WebSocket over TLS.
    Wss,
}

impl OriginScheme {
    /// Returns the lowercase scheme without `://`.
    #[must_use]
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ftp => "ftp",
            Self::Http => "http",
            Self::Https => "https",
            Self::Ws => "ws",
            Self::Wss => "wss",
        }
    }

    /// Returns the default network port for this scheme.
    #[must_use]
    #[inline]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Ftp => 21,
            Self::Http | Self::Ws => 80,
            Self::Https | Self::Wss => 443,
        }
    }

    pub(super) fn parse(scheme: &[u8]) -> Option<Self> {
        match scheme {
            b"ftp" => Some(Self::Ftp),
            b"http" => Some(Self::Http),
            b"https" => Some(Self::Https),
            b"ws" => Some(Self::Ws),
            b"wss" => Some(Self::Wss),
            _ => None,
        }
    }
}

impl fmt::Display for OriginScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for OriginScheme {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// A validated origin host, distinct from the broader URI `Host` grammar.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{
///     AccessControlAllowOriginOwned, OriginDomainView, OriginHost, OriginScheme,
/// };
///
/// let host = OriginHost::Domain(OriginDomainView::new("example.com")?);
/// let origin = AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, host, None)?;
/// assert_eq!(origin.to_string(), "https://example.com");
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum OriginHost<'a> {
    /// A lowercase ASCII domain, possibly with a trailing dot.
    Domain(OriginDomainView<'a>),
    /// A dotted-decimal IPv4 address.
    Ipv4(Ipv4Addr),
    /// An IPv6 address.
    Ipv6(Ipv6Addr),
}

impl fmt::Display for OriginHost<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Domain(domain) => domain.fmt(f),
            Self::Ipv4(address) => address.fmt(f),
            Self::Ipv6(address) => {
                let mut buffer = [0; 39];
                write!(f, "[{}]", super::serialize_ipv6(*address, &mut buffer))
            }
        }
    }
}

/// A validated, serialized ASCII domain in an origin.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::OriginDomainView;
///
/// let domain = OriginDomainView::new("api.example.com")?;
/// assert_eq!(domain.as_str(), "api.example.com");
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OriginDomainView<'a> {
    pub(super) text: &'a str,
}

impl<'a> OriginDomainView<'a> {
    /// Validates a domain for typed origin construction.
    ///
    /// # Errors
    ///
    /// Rejects uppercase, Unicode, IP addresses, empty labels, and other text
    /// outside the existing serialized-origin domain grammar.
    pub fn new(text: &'a str) -> Result<Self, crate::DecodeError> {
        if super::parse_serialized_host(text.as_bytes()) == Some(super::ParsedOriginHost::Domain) {
            Ok(Self { text })
        } else {
            Err(super::invalid_syntax(&crate::FieldName::AccessControlAllowOrigin))
        }
    }

    /// Returns the validated domain, preserving any trailing dot.
    #[must_use]
    #[inline]
    pub const fn as_str(self) -> &'a str {
        self.text
    }
}

impl fmt::Display for OriginDomainView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

impl AsRef<str> for OriginDomainView<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

/// The retained components of a serialized tuple origin.
///
/// Reading these components does not parse or normalize the original value.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{
///     AccessControlAllowOriginKind, AccessControlAllowOriginOwned, OriginScheme,
/// };
///
/// let header = AccessControlAllowOriginOwned::from_origin("https://example.com:8443")?;
/// let AccessControlAllowOriginKind::Origin(origin) = header.kind() else {
///     panic!("expected a serialized tuple origin");
/// };
/// assert_eq!(origin.scheme(), OriginScheme::Https);
/// assert_eq!(origin.port(), Some(8443));
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SerializedOriginView<'a> {
    pub(super) serialized: &'a str,
    pub(super) scheme: OriginScheme,
    pub(super) host: OriginHost<'a>,
    pub(super) port: Option<u16>,
}

impl<'a> SerializedOriginView<'a> {
    /// Returns the complete serialized origin, excluding surrounding whitespace.
    #[must_use]
    #[inline]
    pub const fn as_str(self) -> &'a str {
        self.serialized
    }

    /// Returns the validated scheme.
    #[must_use]
    #[inline]
    pub const fn scheme(self) -> OriginScheme {
        self.scheme
    }

    /// Returns the domain or retained IP address.
    #[must_use]
    #[inline]
    pub const fn host(self) -> OriginHost<'a> {
        self.host
    }

    /// Returns the explicitly serialized port, excluding an omitted default.
    #[must_use]
    #[inline]
    pub const fn port(self) -> Option<u16> {
        self.port
    }

    /// Returns the explicit port or the scheme's default.
    #[must_use]
    #[inline]
    pub const fn effective_port(self) -> u16 {
        match self.port {
            Some(port) => port,
            None => self.scheme.default_port(),
        }
    }
}

impl fmt::Display for SerializedOriginView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.serialized)
    }
}

impl AsRef<str> for SerializedOriginView<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.serialized
    }
}
