// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

/// The validated kind of a URI host.
///
/// Registered names are not necessarily DNS names. Numeric-looking names that
/// are not strict dotted-decimal IPv4 addresses remain registered names.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{HostKind, HostOwned};
///
/// let host = HostOwned::try_from("example.com:8080")?;
/// assert!(matches!(host.kind(), HostKind::RegisteredName(_)));
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HostKind<'a> {
    /// A URI registered name, without percent decoding or DNS resolution.
    RegisteredName(RegisteredNameView<'a>),
    /// A strict dotted-decimal IPv4 address.
    Ipv4(Ipv4Addr),
    /// A parsed IPv6 address; brackets remain in the header's textual accessor.
    Ipv6(Ipv6Addr),
    /// A validated `IPvFuture` literal.
    IpvFuture(IpvFutureView<'a>),
}

impl fmt::Display for HostKind<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RegisteredName(name) => name.fmt(f),
            Self::Ipv4(address) => address.fmt(f),
            Self::Ipv6(address) => write!(f, "[{address}]"),
            Self::IpvFuture(address) => write!(f, "[{address}]"),
        }
    }
}

/// A validated URI registered name and its retained ASCII normalization.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{HostKind, HostOwned};
///
/// let host = HostOwned::try_from("example.com")?;
/// if let HostKind::RegisteredName(name) = host.kind() {
///     assert_eq!(name.as_str(), "example.com");
///     assert_eq!(name.normalized(), "example.com");
/// }
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RegisteredNameView<'a> {
    pub(super) original: &'a str,
    pub(super) normalized: &'a str,
}

impl<'a> RegisteredNameView<'a> {
    /// Returns the original name, including any percent escapes.
    #[must_use]
    #[inline]
    pub const fn as_str(self) -> &'a str {
        self.original
    }

    /// Returns the ASCII name produced by relaxed IDNA validation.
    ///
    /// For names accepted by strict parsing this is the unchanged original
    /// name, not a promise of DNS validity, lowercasing, or percent decoding.
    /// Relaxed IDNA mappings are retained exactly as validated; any mapped
    /// delimiters are not reinterpreted as ports in the original wire value.
    #[must_use]
    #[inline]
    pub const fn normalized(self) -> &'a str {
        self.normalized
    }
}

impl fmt::Display for RegisteredNameView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.original)
    }
}

impl AsRef<str> for RegisteredNameView<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.original
    }
}

/// Validated version and address components of an `IPvFuture` literal.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{HostKind, HostOwned};
///
/// let host = HostOwned::try_from("[v1.fe80::a]")?;
/// if let HostKind::IpvFuture(future) = host.kind() {
///     assert_eq!(future.version(), "1");
///     assert_eq!(future.address(), "fe80::a");
/// }
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct IpvFutureView<'a> {
    pub(super) version: &'a str,
    pub(super) address: &'a str,
}

impl<'a> IpvFutureView<'a> {
    /// Returns the hexadecimal version, without imposing an integer size limit.
    #[must_use]
    #[inline]
    pub const fn version(self) -> &'a str {
        self.version
    }

    /// Returns the address, excluding the version and square brackets.
    #[must_use]
    #[inline]
    pub const fn address(self) -> &'a str {
        self.address
    }
}

impl fmt::Display for IpvFutureView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}.{}", self.version, self.address)
    }
}

/// A validated textual URI port, which may be empty or exceed `u16`.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::HostPortView;
///
/// let port = HostPortView::new("8080")?;
/// assert_eq!(port.as_str(), "8080");
/// assert_eq!(port.to_u16(), Ok(8080));
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HostPortView<'a> {
    pub(super) text: &'a str,
    pub(super) numeric: Result<u16, PortConversionError>,
}

impl<'a> HostPortView<'a> {
    /// Validates a textual port independently of its network-port range.
    ///
    /// # Errors
    ///
    /// Returns a `Host` decode error for non-decimal text.
    pub fn new(text: &'a str) -> Result<Self, crate::DecodeError> {
        Ok(Self {
            text,
            numeric: super::validate_port(text.as_bytes())?,
        })
    }

    /// Returns the original decimal spelling, including leading zeros.
    #[must_use]
    #[inline]
    pub const fn as_str(self) -> &'a str {
        self.text
    }

    /// Returns the retained checked network-port conversion.
    ///
    /// # Errors
    ///
    /// Returns [`PortConversionErrorKind::Empty`] for an empty port, or
    /// [`PortConversionErrorKind::Overflow`] when its value exceeds `u16`.
    #[inline]
    pub const fn to_u16(self) -> Result<u16, PortConversionError> {
        self.numeric
    }
}

impl fmt::Display for HostPortView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)
    }
}

impl AsRef<str> for HostPortView<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl TryFrom<HostPortView<'_>> for u16 {
    type Error = PortConversionError;

    #[inline]
    fn try_from(value: HostPortView<'_>) -> Result<Self, Self::Error> {
        value.to_u16()
    }
}

/// Why a validated textual URI port is not a network port.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{HostPortView, PortConversionErrorKind};
///
/// let empty = HostPortView::new("")?;
/// assert_eq!(
///     empty.to_u16().map_err(|e| e.kind()),
///     Err(PortConversionErrorKind::Empty)
/// );
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum PortConversionErrorKind {
    /// The colon is present but its port text is empty.
    Empty,
    /// The decimal value exceeds `u16::MAX`.
    Overflow,
}

/// A checked conversion failure for a syntactically valid URI port.
///
/// # Examples
///
/// ```rust
/// use http_headers::headers::{HostPortView, PortConversionErrorKind};
///
/// let overflow = HostPortView::new("70000")?;
/// assert_eq!(
///     overflow.to_u16().map_err(|e| e.kind()),
///     Err(PortConversionErrorKind::Overflow)
/// );
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PortConversionError {
    pub(super) kind: PortConversionErrorKind,
}

impl PortConversionError {
    /// Returns the reason conversion failed.
    #[must_use]
    #[inline]
    pub const fn kind(self) -> PortConversionErrorKind {
        self.kind
    }
}

impl fmt::Display for PortConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            PortConversionErrorKind::Empty => "the URI port is empty",
            PortConversionErrorKind::Overflow => "the URI port exceeds u16::MAX",
        })
    }
}

impl Error for PortConversionError {}
