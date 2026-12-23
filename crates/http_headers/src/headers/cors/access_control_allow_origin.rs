// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::ops::Range;
use std::str::{self, FromStr as _};

use super::shared::{
    BYTE_CLASS, CLASS_AUTHORITY, CLASS_DIGIT, CLASS_DOMAIN, CLASS_HEX, CLASS_LABEL_EDGE, CLASS_SCHEME, invalid_syntax, trimmed_range,
};
use crate::sink::{EncodedValues, FieldSink, InsertError};
use crate::source::FieldSource;
use crate::{DecodeError, DecodeErrorKind, Field, FieldName, FieldValue, FieldValueRef};

mod components;
pub use components::{AccessControlAllowOriginKind, OriginDomainView, OriginHost, OriginScheme, SerializedOriginView};

/// Defines the `Access-Control-Allow-Origin` header.
///
/// Serialized tuple origins are limited to the `ftp`, `http`, `https`, `ws`,
/// and `wss` schemes. Origins that serialize opaquely are represented by the
/// case-sensitive `null` value rather than a scheme-and-host value.
///
/// # Specification
///
/// Defined by the Fetch standard's
/// [CORS protocol and credentials section](https://fetch.spec.whatwg.org/#http-access-control-allow-origin).
///
/// # Examples
///
/// ```rust
/// # #[cfg(feature = "http")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use http::HeaderMap;
/// use http_headers::Field;
/// use http_headers::headers::{AccessControlAllowOrigin, AccessControlAllowOriginOwned};
///
/// let mut map = HeaderMap::new();
/// AccessControlAllowOrigin::insert(&mut map, AccessControlAllowOriginOwned::wildcard())?;
/// assert!(AccessControlAllowOrigin::view(&map)?.is_some());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }
/// # #[cfg(not(feature = "http"))]
/// # fn main() {}
/// ```
#[derive(Debug)]
pub struct AccessControlAllowOrigin {
    _private: (),
}

/// Owned value for the `Access-Control-Allow-Origin` header.
///
/// # Specification
///
/// Defined by the Fetch standard's [CORS protocol and credentials section].
///
/// # Examples
///
/// ```rust
/// let value =
///     http_headers::headers::AccessControlAllowOriginOwned::try_from("https://example.com")?;
/// assert_eq!(value.origin()?, Some("https://example.com"));
/// # Ok::<(), http_headers::DecodeError>(())
/// ```
///
/// `Access-Control-Allow-Origin: *` permits a wildcard origin,
/// `Access-Control-Allow-Origin: null` carries the opaque origin, and
/// `Access-Control-Allow-Origin: https://api.example.com:8443` carries a
/// serialized origin.
///
/// [CORS protocol and credentials section]: https://fetch.spec.whatwg.org/#http-access-control-allow-origin
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct AccessControlAllowOriginOwned {
    value: FieldValue,
    parsed: ParsedOrigin,
}

/// Borrowed value for the `Access-Control-Allow-Origin` header.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
/// # Examples
///
/// ```
/// # #[cfg(feature = "http")]
/// # fn main() -> Result<(), http_headers::DecodeError> {
/// use http::{HeaderMap, HeaderValue};
/// use http_headers::Field;
/// use http_headers::headers::{AccessControlAllowOrigin, AccessControlAllowOriginView};
///
/// let mut headers = HeaderMap::new();
/// headers.insert(
///     "access-control-allow-origin",
///     HeaderValue::from_static("null"),
/// );
/// let value: AccessControlAllowOriginView<'_> =
///     AccessControlAllowOrigin::view(&headers)?.expect("present");
/// assert!(value.is_null());
/// assert_eq!(value.as_str(), "null");
/// # Ok::<(), http_headers::DecodeError>(())
/// # }
/// # #[cfg(not(feature = "http"))]
/// # fn main() {}
/// ```
pub struct AccessControlAllowOriginView<'a> {
    value: FieldValueRef<'a>,
    serialized: &'a str,
    kind: OriginKind,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ParsedOrigin {
    start: usize,
    end: usize,
    kind: OriginKind,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum OriginKind {
    Wildcard,
    Null,
    Origin(ParsedTuple),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ParsedTuple {
    scheme: OriginScheme,
    host_start: usize,
    host_end: usize,
    host: ParsedOriginHost,
    port: Option<u16>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ParsedOriginHost {
    Domain,
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
}

impl OriginKind {
    fn project(self, serialized: &str) -> AccessControlAllowOriginKind<'_> {
        match self {
            Self::Wildcard => AccessControlAllowOriginKind::Wildcard,
            Self::Null => AccessControlAllowOriginKind::Null,
            Self::Origin(tuple) => AccessControlAllowOriginKind::Origin(SerializedOriginView {
                serialized,
                scheme: tuple.scheme,
                host: match tuple.host {
                    ParsedOriginHost::Domain => OriginHost::Domain(OriginDomainView {
                        text: &serialized[tuple.host_start..tuple.host_end],
                    }),
                    ParsedOriginHost::Ipv4(address) => OriginHost::Ipv4(address),
                    ParsedOriginHost::Ipv6(address) => OriginHost::Ipv6(address),
                },
                port: tuple.port,
            }),
        }
    }
}

impl fmt::Debug for AccessControlAllowOriginOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.value.is_sensitive() {
            return f
                .debug_struct("AccessControlAllowOriginOwned")
                .field("redacted", &true)
                .finish_non_exhaustive();
        }
        f.debug_struct("AccessControlAllowOriginOwned")
            .field("kind", &self.parsed.kind)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for AccessControlAllowOriginView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.value.is_sensitive() {
            return f
                .debug_struct("AccessControlAllowOriginView")
                .field("redacted", &true)
                .finish_non_exhaustive();
        }
        f.debug_struct("AccessControlAllowOriginView")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl AccessControlAllowOriginOwned {
    /// Constructs a canonical serialized origin from validated components.
    ///
    /// Default ports are omitted. IPv6 uses compressed lowercase hexadecimal,
    /// including for IPv4-mapped addresses; no path or trailing slash is added.
    ///
    /// # Errors
    ///
    /// Construction from validated components currently cannot fail; the
    /// [`Result`] return type is retained for API compatibility. The 253-byte
    /// length limit applies to the domain host alone, which is validated
    /// separately from any explicit port.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::net::Ipv6Addr;
    ///
    /// use http_headers::headers::{
    ///     AccessControlAllowOriginKind, AccessControlAllowOriginOwned, OriginHost, OriginScheme,
    /// };
    ///
    /// let value = AccessControlAllowOriginOwned::from_parts(
    ///     OriginScheme::Https,
    ///     OriginHost::Ipv6(Ipv6Addr::LOCALHOST),
    ///     Some(443),
    /// )?;
    /// assert_eq!(value.to_str()?, "https://[::1]");
    /// if let AccessControlAllowOriginKind::Origin(origin) = value.kind() {
    ///     assert_eq!(origin.port(), None);
    ///     assert_eq!(origin.effective_port(), 443);
    /// }
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    #[expect(
        clippy::unnecessary_wraps,
        reason = "preserves the public fallible signature for API compatibility"
    )]
    pub fn from_parts(scheme: OriginScheme, host: OriginHost<'_>, port: Option<u16>) -> Result<Self, DecodeError> {
        // #[gamma::skip(literal.int_decrement, literal.int_increment, literal.int_to_zero, literal.int_to_one, tag = "equivalent", reason = "These are initial capacity estimates; host serialization grows the buffer independently")]
        let host_capacity = match host {
            OriginHost::Domain(domain) => domain.as_str().len(),
            OriginHost::Ipv4(_) => 15,
            OriginHost::Ipv6(_) => 41,
        };
        let port = port.filter(|port| *port != scheme.default_port());
        let mut port_buf = itoa::Buffer::new();
        let port_str = port.map(|port| port_buf.format(port));
        let port_capacity = port_str.map_or(0, |digits| 1 + digits.len());
        let capacity = scheme
            .as_str()
            .len()
            .saturating_add(3)
            .saturating_add(host_capacity)
            .saturating_add(port_capacity);
        let mut serialized = super::super::shared::WireBuf::with_capacity(capacity);
        serialized.push_str(scheme.as_str());
        serialized.push_bytes(b"://");
        let host_start = serialized.len();
        let host = match host {
            OriginHost::Domain(domain) => {
                serialized.push_str(domain.as_str());
                ParsedOriginHost::Domain
            }
            OriginHost::Ipv4(address) => {
                let octets = address.octets();
                serialized.push_u64(u64::from(octets[0]));
                serialized.push(b'.');
                serialized.push_u64(u64::from(octets[1]));
                serialized.push(b'.');
                serialized.push_u64(u64::from(octets[2]));
                serialized.push(b'.');
                serialized.push_u64(u64::from(octets[3]));
                ParsedOriginHost::Ipv4(address)
            }
            OriginHost::Ipv6(address) => {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "The IPv6 serializer overwrites every byte of its returned prefix; unused initialized bytes are never included in the origin")]
                let mut buffer = [0; 39];
                serialized.push(b'[');
                serialized.push_str(serialize_ipv6(address, &mut buffer));
                serialized.push(b']');
                ParsedOriginHost::Ipv6(address)
            }
        };
        let host_end = serialized.len();
        if let Some(digits) = port_str {
            serialized.push(b':');
            serialized.push_str(digits);
        }
        let end = serialized.len();
        Ok(Self {
            value: serialized.into_validated_field_value(false),
            parsed: ParsedOrigin {
                start: 0,
                end,
                kind: OriginKind::Origin(ParsedTuple {
                    scheme,
                    host_start,
                    host_end,
                    host,
                    port,
                }),
            },
        })
    }

    /// Returns wildcard, null, or retained serialized-origin components.
    #[must_use]
    #[inline]
    #[expect(clippy::missing_panics_doc, reason = "the offsets are private and validated at construction")]
    pub fn kind(&self) -> AccessControlAllowOriginKind<'_> {
        self.parsed.kind.project(
            self.to_str()
                .expect("semantic offsets were validated when constructing this origin"),
        )
    }

    /// Borrows the original bytes and retained components without parsing again.
    #[must_use]
    #[inline]
    #[expect(clippy::missing_panics_doc, reason = "the offsets are private and validated at construction")]
    pub fn as_view(&self) -> AccessControlAllowOriginView<'_> {
        AccessControlAllowOriginView {
            value: self.value.as_field_value_ref(),
            serialized: self
                .to_str()
                .expect("semantic offsets were validated when constructing this origin"),
            kind: self.parsed.kind,
        }
    }

    /// Returns the original field value, including surrounding whitespace.
    #[must_use]
    #[inline]
    pub const fn as_field_value(&self) -> &FieldValue {
        &self.value
    }

    /// Constructs the wildcard value.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// use http_headers::headers::AccessControlAllowOriginOwned;
    ///
    /// let value = AccessControlAllowOriginOwned::wildcard();
    /// assert!(value.is_wildcard());
    /// assert_eq!(value.to_str()?, "*");
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub const fn wildcard() -> Self {
        Self {
            value: FieldValue::from_static("*"),
            parsed: ParsedOrigin {
                start: 0,
                end: 1,
                kind: OriginKind::Wildcard,
            },
        }
    }

    /// Constructs the case-sensitive `null` origin value.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// use http_headers::headers::AccessControlAllowOriginOwned;
    ///
    /// let value = AccessControlAllowOriginOwned::null();
    /// assert!(value.is_null());
    /// assert_eq!(value.to_str()?, "null");
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub const fn null() -> Self {
        Self {
            value: FieldValue::from_static("null"),
            parsed: ParsedOrigin {
                start: 0,
                end: 4,
                kind: OriginKind::Null,
            },
        }
    }

    /// Constructs a serialized origin.
    ///
    /// This accepts tuple origins with the `ftp`, `http`, `https`, `ws`, and
    /// `wss` schemes. Origins that serialize opaquely must use [`Self::null`].
    /// Paths, queries, fragments, user information, uppercase schemes or
    /// domains, and non-serialized IP addresses are rejected.
    ///
    /// # Errors
    ///
    /// Returns an error if `origin` is not a serialized origin.
    /// # Examples
    ///
    /// ```
    /// use http_headers::headers::AccessControlAllowOriginOwned;
    ///
    /// let value = AccessControlAllowOriginOwned::from_origin("https://example.com")?;
    /// assert_eq!(value.origin()?, Some("https://example.com"));
    /// assert!(!value.is_wildcard());
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn from_origin(origin: impl AsRef<str>) -> Result<Self, DecodeError> {
        let parsed = Self::try_from(origin.as_ref())?;
        if matches!(parsed.parsed.kind, OriginKind::Origin(_)) {
            Ok(parsed)
        } else {
            Err(invalid_syntax(&FieldName::AccessControlAllowOrigin))
        }
    }

    #[cfg(any(test, all(feature = "serde", feature = "headers-cors")))]
    pub(crate) const fn field_value(&self) -> &FieldValue {
        &self.value
    }

    /// Returns whether this is the wildcard value.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// use http_headers::headers::AccessControlAllowOriginOwned;
    ///
    /// let wildcard = AccessControlAllowOriginOwned::wildcard();
    /// let origin = AccessControlAllowOriginOwned::from_origin("https://example.com")?;
    /// assert!(wildcard.is_wildcard());
    /// assert!(!origin.is_wildcard());
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub const fn is_wildcard(&self) -> bool {
        matches!(self.parsed.kind, OriginKind::Wildcard)
    }

    /// Returns whether this is the `null` origin value.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// use http_headers::headers::AccessControlAllowOriginOwned;
    ///
    /// let null = AccessControlAllowOriginOwned::null();
    /// let wildcard = AccessControlAllowOriginOwned::wildcard();
    /// assert!(null.is_null());
    /// assert!(!wildcard.is_null());
    /// ```
    pub const fn is_null(&self) -> bool {
        matches!(self.parsed.kind, OriginKind::Null)
    }

    /// Returns a serialized origin, excluding wildcard and `null`.
    ///
    /// # Errors
    ///
    /// Returns an error if stored metadata does not match the field value.
    /// # Examples
    ///
    /// ```rust
    /// let value =
    ///     http_headers::headers::AccessControlAllowOriginOwned::try_from("https://example.com")?;
    /// assert_eq!(value.origin()?, Some("https://example.com"));
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn origin(&self) -> Result<Option<&str>, DecodeError> {
        if !matches!(self.parsed.kind, OriginKind::Origin(_)) {
            return Ok(None);
        }
        semantic_str(
            &FieldName::AccessControlAllowOrigin,
            self.value.as_bytes(),
            self.parsed.start..self.parsed.end,
        )
        .map(Some)
    }

    /// Returns the semantic value after surrounding optional whitespace.
    ///
    /// # Errors
    ///
    /// Returns an error if stored metadata does not match the field value.
    /// # Examples
    ///
    /// ```
    /// use http_headers::headers::AccessControlAllowOriginOwned;
    ///
    /// let null = AccessControlAllowOriginOwned::try_from(" null ")?;
    /// let origin = AccessControlAllowOriginOwned::from_origin("https://example.com")?;
    /// assert_eq!(null.to_str()?, "null");
    /// assert_eq!(origin.to_str()?, "https://example.com");
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn to_str(&self) -> Result<&str, DecodeError> {
        semantic_str(
            &FieldName::AccessControlAllowOrigin,
            self.value.as_bytes(),
            self.parsed.start..self.parsed.end,
        )
    }

    /// Returns reusable wire storage.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// use http_headers::headers::AccessControlAllowOriginOwned;
    ///
    /// let value = AccessControlAllowOriginOwned::from_origin("https://example.com")?;
    /// let field_value = value.into_field_value();
    /// assert_eq!(field_value.as_bytes(), b"https://example.com");
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub fn into_field_value(self) -> FieldValue {
        self.into()
    }
}

super::super::shared::impl_field_value_conversion!(AccessControlAllowOriginOwned, |value| value.value);

impl fmt::Display for AccessControlAllowOriginOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_str().map_err(|_invalid| fmt::Error)?)
    }
}

impl<'a> AccessControlAllowOriginView<'a> {
    /// Returns wildcard, null, or retained serialized-origin components.
    #[must_use]
    #[inline]
    pub fn kind(self) -> AccessControlAllowOriginKind<'a> {
        self.kind.project(self.serialized)
    }

    /// Returns whether this is the wildcard value.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), http_headers::DecodeError> {
    /// use http::{HeaderMap, HeaderValue};
    /// use http_headers::Field;
    /// use http_headers::headers::AccessControlAllowOrigin;
    ///
    /// let mut headers = HeaderMap::new();
    /// headers.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    /// let value = AccessControlAllowOrigin::view(&headers)?.expect("present");
    /// assert!(value.is_wildcard());
    /// assert_eq!(value.origin(), None);
    /// # Ok::<(), http_headers::DecodeError>(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    pub const fn is_wildcard(self) -> bool {
        matches!(self.kind, OriginKind::Wildcard)
    }

    /// Returns whether this is the `null` origin value.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), http_headers::DecodeError> {
    /// use http::{HeaderMap, HeaderValue};
    /// use http_headers::Field;
    /// use http_headers::headers::AccessControlAllowOrigin;
    ///
    /// let mut headers = HeaderMap::new();
    /// headers.insert(
    ///     "access-control-allow-origin",
    ///     HeaderValue::from_static("null"),
    /// );
    /// let value = AccessControlAllowOrigin::view(&headers)?.expect("present");
    /// assert!(value.is_null());
    /// assert_eq!(value.origin(), None);
    /// # Ok::<(), http_headers::DecodeError>(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    pub const fn is_null(self) -> bool {
        matches!(self.kind, OriginKind::Null)
    }

    /// Returns a serialized origin, excluding wildcard and `null`.
    #[must_use]
    /// # Examples
    ///
    /// ```rust
    /// let value =
    ///     http_headers::headers::AccessControlAllowOriginOwned::try_from("https://example.com")?;
    /// assert_eq!(value.origin()?, Some("https://example.com"));
    /// # Ok::<(), http_headers::DecodeError>(())
    /// ```
    pub const fn origin(self) -> Option<&'a str> {
        if matches!(self.kind, OriginKind::Origin(_)) {
            Some(self.serialized)
        } else {
            None
        }
    }

    /// Returns the semantic value after surrounding optional whitespace.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), http_headers::DecodeError> {
    /// use http::{HeaderMap, HeaderValue};
    /// use http_headers::Field;
    /// use http_headers::headers::AccessControlAllowOrigin;
    ///
    /// let mut headers = HeaderMap::new();
    /// headers.insert(
    ///     "access-control-allow-origin",
    ///     HeaderValue::from_static(" https://example.com "),
    /// );
    /// let value = AccessControlAllowOrigin::view(&headers)?.expect("present");
    /// assert_eq!(value.as_str(), "https://example.com");
    /// assert_eq!(value.origin(), Some("https://example.com"));
    /// # Ok::<(), http_headers::DecodeError>(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    pub const fn as_str(self) -> &'a str {
        self.serialized
    }

    /// Returns the original field value.
    #[must_use]
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use http::{HeaderMap, HeaderValue};
    /// use http_headers::Field;
    /// use http_headers::headers::AccessControlAllowOrigin;
    ///
    /// let mut headers = HeaderMap::new();
    /// headers.insert(
    ///     "access-control-allow-origin",
    ///     HeaderValue::from_static(" https://example.com "),
    /// );
    /// let value = AccessControlAllowOrigin::view(&headers)?.expect("present");
    /// assert_eq!(value.as_field_value().to_str()?, " https://example.com ");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    pub const fn as_field_value(self) -> FieldValueRef<'a> {
        self.value
    }
}

impl AsRef<str> for AccessControlAllowOriginView<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.serialized
    }
}

impl Field for AccessControlAllowOrigin {
    type View<'a> = AccessControlAllowOriginView<'a>;
    type Owned = AccessControlAllowOriginOwned;

    fn name() -> &'static FieldName {
        &FieldName::AccessControlAllowOrigin
    }

    #[inline]
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "The unused decode mode is the only defaultable parameter; generic &S has no Default bound")]
    fn view_with<S>(source: &S, _mode: crate::DecodeMode) -> Result<Option<Self::View<'_>>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        let Some(lines) = source.lines(Self::name()) else {
            return Ok(None);
        };
        lines.validate_custom_source()?;
        let value = lines.exactly_one()?;
        let (parsed, serialized) = parse_allow_origin_value(value)?;
        Ok(Some(AccessControlAllowOriginView {
            value,
            serialized,
            kind: parsed.kind,
        }))
    }

    /// Parses before cloning into owned storage so malformed headers fail without allocating.
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "The unused decode mode is the only defaultable parameter; generic &S has no Default bound")]
    fn owned_with<S>(source: &S, _mode: crate::DecodeMode) -> Result<Option<Self::Owned>, DecodeError>
    where
        S: FieldSource + ?Sized,
    {
        let Some(lines) = source.lines(Self::name()) else {
            return Ok(None);
        };
        lines.validate_custom_source()?;
        let mut repeated = lines.repeated();
        let value = repeated.next().expect("FieldLines always contains at least one field line");
        if repeated.next().is_some() {
            return Err(DecodeError::new(Self::name(), DecodeErrorKind::UnexpectedMultipleValues));
        }
        let parsed = parse_allow_origin_value(value)?.0;
        let owned = lines.exactly_one_owned()?;
        Ok(Some(AccessControlAllowOriginOwned { value: owned, parsed }))
    }

    fn insert<S>(sink: &mut S, value: Self::Owned) -> Result<(), InsertError>
    where
        S: FieldSink + ?Sized,
    {
        sink.set_values(Self::name(), EncodedValues::single(value.value))
    }
}

super::super::shared::impl_string_conversions!(
    AccessControlAllowOriginOwned,
    &FieldName::AccessControlAllowOrigin,
    invalid_syntax,
    value
);

impl TryFrom<FieldValue> for AccessControlAllowOriginOwned {
    type Error = DecodeError;

    fn try_from(value: FieldValue) -> Result<Self, Self::Error> {
        let parsed = parse_allow_origin_value(value.as_field_value_ref())?.0;
        Ok(Self { value, parsed })
    }
}
#[inline]
fn parse_allow_origin_value(value: FieldValueRef<'_>) -> Result<(ParsedOrigin, &str), DecodeError> {
    let range = trimmed_range(value.as_bytes());
    let fast_range = range.clone();
    // #[gamma::skip(call.replace_with_default, call_result.default, tag = "equivalent", reason = "None uses semantic_str to validate and borrow the identical visible ASCII slice; the optional shortcut does not change retained offsets")]
    let shortcut = visible_ascii_str(value, fast_range);
    let serialized = shortcut.map_or_else(
        || semantic_str(&FieldName::AccessControlAllowOrigin, value.as_bytes(), range.clone()),
        Ok,
    )?;
    let kind = match serialized.as_bytes() {
        b"*" => OriginKind::Wildcard,
        b"null" => OriginKind::Null,
        origin => OriginKind::Origin(parse_serialized_origin(origin).ok_or_else(|| invalid_syntax(&FieldName::AccessControlAllowOrigin))?),
    };
    Ok((
        ParsedOrigin {
            start: range.start,
            end: range.end,
            kind,
        },
        serialized,
    ))
}

fn parse_serialized_origin(origin: &[u8]) -> Option<ParsedTuple> {
    if let Some(valid) = common_http_origin(origin) {
        return valid.then(|| {
            let scheme = if origin.starts_with(b"https:") {
                OriginScheme::Https
            } else {
                OriginScheme::Http
            };
            ParsedTuple {
                scheme,
                host_start: scheme.as_str().len() + 3,
                host_end: origin.len(),
                host: ParsedOriginHost::Domain,
                port: None,
            }
        });
    }
    let (scheme, authority) = split_scheme(origin)?;
    let typed_scheme = OriginScheme::parse(scheme)?;
    let (host, host_len, port) = parse_serialized_authority(authority, scheme)?;
    let host_start = scheme.len() + 3;
    Some(ParsedTuple {
        scheme: typed_scheme,
        host_start,
        host_end: host_start + host_len,
        host,
        port,
    })
}

fn common_http_origin(origin: &[u8]) -> Option<bool> {
    let host = origin.strip_prefix(b"https://").or_else(|| origin.strip_prefix(b"http://"))?;
    let host = host.strip_suffix(b".").unwrap_or(host);
    if host.is_empty() {
        return Some(false);
    }
    if host.len() > 253 {
        return None;
    }

    let mut label_start = 0_usize;
    let mut saw_non_digit = false;
    for (index, &byte) in host.iter().enumerate() {
        let class = BYTE_CLASS[usize::from(byte)];
        if class & CLASS_DOMAIN != 0 {
            saw_non_digit |= class & CLASS_DIGIT == 0;
            continue;
        }
        if byte == b'.' {
            if !valid_domain_label(&host[label_start..index]) {
                return Some(false);
            }
            label_start = index + 1;
            continue;
        }
        // A port or an IP-literal needs the general authority rules; any other
        // byte is outside `reg-name`, which those rules also reject.
        return (byte != b':' && byte != b'[').then_some(false);
    }
    if !saw_non_digit {
        return None;
    }
    Some(valid_domain_label(&host[label_start..]))
}

#[inline]
fn valid_domain_label(label: &[u8]) -> bool {
    let (Some(&first), Some(&last)) = (label.first(), label.last()) else {
        return false;
    };
    label.len() <= 63 && BYTE_CLASS[usize::from(first)] & CLASS_LABEL_EDGE != 0 && BYTE_CLASS[usize::from(last)] & CLASS_LABEL_EDGE != 0
}

/// Splits a serialized origin at its first `://` and validates the scheme.
fn split_scheme(origin: &[u8]) -> Option<(&[u8], &[u8])> {
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Starting at one skips only the first byte; the unchanged final lowercase-ASCII check already proves that byte belongs to CLASS_SCHEME")]
    let mut index = 0_usize;
    while let Some(&byte) = origin.get(index) {
        if byte == b':' {
            // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            break;
        }
        if BYTE_CLASS[usize::from(byte)] & CLASS_SCHEME == 0 {
            return None;
        }
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        index +=
        // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        1;
    }
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "index is bounded by the byte slice length, at most isize::MAX; adding three therefore cannot overflow usize")]
    let rest = index.checked_add(3)?;
    if !origin.first().is_some_and(u8::is_ascii_lowercase) || origin.get(index..rest) != Some(b"://".as_slice()) {
        return None;
    }
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The successful get(index..rest) comparison above proves index and rest are both within the origin slice")]
    Some((origin.get(..index)?, origin.get(rest..)?))
}

fn parse_serialized_authority(authority: &[u8], scheme: &[u8]) -> Option<(ParsedOriginHost, usize, Option<u16>)> {
    let (&first, rest) = authority.split_first()?;

    if first == b'[' {
        if
        // #[gamma::skip(cond.always_false, iter.any_to_all, bitwise.and_to_or, literal.int_increment, tag = "equivalent", reason = "The following bracket split, canonical IPv6 parser, and strict port-suffix parser independently validate every authority byte; this prefilter can only decline a shortcut")]
        rest
            .iter()
            .any(|byte| BYTE_CLASS[usize::from(*byte)] & CLASS_AUTHORITY == 0 && *byte != b':')
        {
            return None;
        }
        let close = rest.iter().position(|byte| *byte == b']')?;
        let (host, suffix) = rest.split_at(close);
        let address = parse_serialized_ipv6(host)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "split_at(close) leaves the located closing bracket as suffix[0], so suffix has at least one byte and get(1..) cannot fail")]
        let port = parse_serialized_port_suffix(suffix.get(1..)?, scheme)?;
        return Some((ParsedOriginHost::Ipv6(address), close + 2, port));
    }

    let mut colon = None;
    for (index, &byte) in authority.iter().enumerate() {
        if BYTE_CLASS[usize::from(byte)] & CLASS_AUTHORITY != 0 {
            continue;
        }
        if
        // #[gamma::skip(logical.or_remove_right, tag = "equivalent", reason = "Keeping only the last colon leaves any earlier colon inside host, which parse_serialized_host necessarily rejects as neither a domain nor IPv4")]
        byte != b':' || colon.is_some() {
            return None;
        }
        colon = Some(index);
    }

    let (host, port) = match colon {
        Some(index) => (authority.get(..index).unwrap_or_default(), authority.get(index.saturating_add(1)..)),
        None => (authority, None),
    };
    let port = match port {
        Some(port) => Some(parse_serialized_port(port, scheme)?),
        None => None,
    };
    Some((parse_serialized_host(host)?, host.len(), port))
}

#[expect(clippy::option_option, reason = "outer None is invalid syntax; inner None is a valid absent port")]
fn parse_serialized_port_suffix(suffix: &[u8], scheme: &[u8]) -> Option<Option<u16>> {
    match suffix.split_first() {
        None => Some(None),
        Some((&b':', port)) => parse_serialized_port(port, scheme).map(Some),
        Some(_) => None,
    }
}

fn parse_serialized_port(port: &[u8], scheme: &[u8]) -> Option<u16> {
    if port.is_empty()
        || port.len() >
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "A six-digit nonzero-leading decimal is at least 100000 and fails u16 conversion; leading-zero forms remain rejected and larger lengths still return before arithmetic")]
        5
        || (port.len() > 1 && port.first() == Some(&b'0'))
    {
        return None;
    }
    let mut value = 0_u32;
    for &byte in port {
        if BYTE_CLASS[usize::from(byte)] & CLASS_DIGIT == 0 {
            return None;
        }
        value = value * 10 + u32::from(byte.wrapping_sub(b'0'));
    }
    let value = u16::try_from(value).ok()?;
    if OriginScheme::parse(scheme).is_some_and(|scheme| value == scheme.default_port()) {
        return None;
    }
    Some(value)
}

fn parse_serialized_host(host: &[u8]) -> Option<ParsedOriginHost> {
    let host = match host.split_last() {
        Some((&b'.', head)) => head,
        _ => host,
    };
    if
    // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "An empty host reaches parsed_label_classes with an empty label, yielding false numeric/domain classes and therefore None")]
    host.is_empty() || host.len() > 253 {
        return None;
    }
    let mut label_count = 0_usize;
    let mut all_numeric = true;
    let mut valid_ipv4 = true;
    let mut valid_domain = true;
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "A successful IPv4 result has exactly four labels and overwrites all four octets; domain results do not retain this array")]
    let mut octets = [0; 4];
    let mut start = 0_usize;
    let mut common = u8::MAX;
    for (index, &byte) in host.iter().enumerate() {
        if byte != b'.' {
            common &= BYTE_CLASS[usize::from(byte)];
            continue;
        }
        let label = host.get(start..index).unwrap_or_default();
        let (numeric, ipv4, domain) = parsed_label_classes(label, common);
        all_numeric &= numeric;
        valid_ipv4 &= ipv4.is_some();
        if let Some(octet) = octets.get_mut(label_count) {
            *octet = ipv4.unwrap_or_default();
        }
        valid_domain &= domain;
        label_count = label_count.saturating_add(1);
        start = index.saturating_add(1);
        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "Without this reset common accumulates earlier labels; a lost digit/domain class already cleared all_numeric/valid_domain, and IPv4 octets are returned only when every label remained numeric")]
        common = u8::MAX;
    }
    let label = host.get(start..).unwrap_or_default();
    let (numeric, ipv4, domain) = parsed_label_classes(label, common);
    all_numeric &= numeric;
    valid_ipv4 &= ipv4.is_some();
    if let Some(octet) = octets.get_mut(label_count) {
        *octet = ipv4.unwrap_or_default();
    }
    valid_domain &= domain;
    label_count = label_count.saturating_add(1);

    if all_numeric {
        (label_count == 4 && valid_ipv4).then_some(ParsedOriginHost::Ipv4(Ipv4Addr::from(octets)))
    } else {
        valid_domain.then_some(ParsedOriginHost::Domain)
    }
}

/// Classifies one host label as numeric, a valid IPv4 octet, and a valid domain label.
///
/// `common` is the intersection of the byte classes of every byte in `label`.
fn parsed_label_classes(label: &[u8], common: u8) -> (bool, Option<u8>, bool) {
    let (Some(&first), Some(&last)) = (label.first(), label.last()) else {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "The tuple default is exactly (false, None, false), the value already returned for an empty label")]
        return (false, None, false);
    };

    let numeric = common & CLASS_DIGIT != 0;
    let ipv4 = if numeric
        && label.len() <=
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "A four-digit nonzero-leading decimal cannot fit u8; leading-zero labels still fail the unchanged canonicality check")]
        3
        && (label.len() == 1 || first != b'0')
    {
        let mut value = 0_u32;
        for &byte in label {
            value = value * 10 + u32::from(byte.wrapping_sub(b'0'));
        }
        u8::try_from(value).ok()
    } else {
        None
    };
    let domain = common & CLASS_DOMAIN != 0
        && label.len() <= 63
        && BYTE_CLASS[usize::from(first)] & CLASS_LABEL_EDGE != 0
        && BYTE_CLASS[usize::from(last)] & CLASS_LABEL_EDGE != 0;

    (numeric, ipv4, domain)
}

#[inline(never)] // Keep IPv6 parsing and formatting off the domain-origin stack.
fn parse_serialized_ipv6(address: &[u8]) -> Option<Ipv6Addr> {
    // Canonical hexadecimal IPv6 has at most eight four-digit groups and seven colons.
    if
    // #[gamma::skip(logical.or_remove_left, logical.or_remove_right, logical.or_to_and, literal.int_increment, tag = "equivalent", reason = "The following UTF-8 conversion, standard IPv6 parser, and exact canonical reserialization comparison reject every empty, oversized, or non-hex address that bypasses this prefilter")]
    address.is_empty()
        || address.len() > 39
        || address
            .iter()
            .any(|byte| BYTE_CLASS[usize::from(*byte)] & CLASS_HEX == 0 && *byte != b':')
    {
        return None;
    }
    let text = http_headers_simd::ascii_str(address).expect("serialized IPv6 bytes are ASCII");
    let parsed = Ipv6Addr::from_str(text).ok()?;
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "serialize_ipv6 overwrites every byte in the returned prefix; the unwritten array tail is never read")]
    let mut buffer = [0; 39];
    (serialize_ipv6(parsed, &mut buffer).as_bytes() == address).then_some(parsed)
}

fn serialize_ipv6(address: Ipv6Addr, serialized: &mut [u8; 39]) -> &str {
    let segments = address.segments();
    let mut longest_start = None;
    let mut longest_len = 1_usize;
    let mut index = 0_usize;
    while index < segments.len() {
        if
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        segments[index] != 0 {
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            index +=
            // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            1;
            // #[gamma::skip(loop.delete_continue, tag = "equivalent", reason = "After incrementing past this nonzero segment, falling through scans the same next zero run as the next outer iteration; another nonzero or end only produces a discarded zero-length run")]
            continue;
        }
        let start = index;
        while
        // #[gamma::skip(cond.negate, relational.lt_to_gt, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        index < segments.len() &&
        // #[gamma::skip(relational.eq_to_ne, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        segments[index] ==
        // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        0
        {
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            index +=
            // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            1;
        }
        let len = index - start;
        if len > longest_len {
            longest_start = Some(start);
            longest_len = len;
        }
    }

    let mut written = 0_usize;
    let mut index = 0_usize;
    while index < segments.len() {
        if longest_start == Some(index) {
            serialized[written..written + 2].copy_from_slice(b"::");
            written += 2;
            index += longest_len;
            continue;
        }
        if written != 0 && serialized[written - 1] != b':' {
            serialized[written] = b':';
            written += 1;
        }
        written += write_hex_segment(segments[index], &mut serialized[written..]);
        index += 1;
    }
    http_headers_simd::ascii_str(&serialized[..written]).expect("IPv6 serialization writes only ASCII hexadecimal digits and colons")
}

fn write_hex_segment(segment: u16, output: &mut [u8]) -> usize {
    let digits = b"0123456789abcdef";
    let leading_zeros = segment.leading_zeros() as usize / 4;
    let count = 4_usize.saturating_sub(leading_zeros).max(1);
    for (index, slot) in output[..count].iter_mut().enumerate() {
        let shift = (count - index - 1) * 4;
        *slot = digits[usize::from((segment >> shift) & 0xf)];
    }
    count
}

#[cfg(test)]
fn valid_h16_sequence(sequence: &[u8]) -> Option<usize> {
    if sequence.is_empty() {
        return Some(0);
    }
    let mut count = 0_usize;
    for block in sequence.split(|byte| *byte == b':') {
        if block.is_empty()
            || block.len() > 4
            || (block.len() > 1 && block.first() == Some(&b'0'))
            || !block.iter().all(|byte| BYTE_CLASS[usize::from(*byte)] & CLASS_HEX != 0)
        {
            return None;
        }
        count = count.checked_add(1)?;
    }
    Some(count)
}

/// Borrows `range` of a field value made only of visible ASCII.
///
/// A serialized origin never leaves that alphabet, so the branch-free ASCII
/// reduction settles the conversion far more cheaply than the general UTF-8
/// validator, which is left to handle everything else.
fn visible_ascii_str(value: FieldValueRef<'_>, range: Range<usize>) -> Option<&str> {
    http_headers_simd::ascii_str(value.as_bytes().get(range)?)
}

fn semantic_str<'a>(name: &'static FieldName, bytes: &'a [u8], range: Range<usize>) -> Result<&'a str, DecodeError> {
    let bytes = bytes.get(range).ok_or_else(|| invalid_syntax(name))?;
    str::from_utf8(bytes).map_err(|_invalid| DecodeError::new(name, DecodeErrorKind::InvalidUtf8))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    fn mixed_domain_and_ipv4_labels_preserve_the_host_kind() {
        assert!(matches!(
            super::parse_serialized_host(b"123.example"),
            Some(super::ParsedOriginHost::Domain)
        ));
        assert_eq!(
            super::parse_serialized_host(b"192.0.2.7"),
            Some(super::ParsedOriginHost::Ipv4(std::net::Ipv4Addr::new(192, 0, 2, 7)))
        );
    }

    #[test]
    fn origin_display_propagates_invalid_retained_bounds() {
        use std::fmt;

        let mut origin = super::AccessControlAllowOriginOwned::wildcard();
        origin.parsed.start = 2;
        let mut output = String::new();
        fmt::write(&mut output, format_args!("{origin}")).unwrap_err();
        assert!(output.is_empty());
    }

    #[test]
    fn origin_cache_distinguishes_invalid_from_unrecognized() {
        assert_eq!(super::common_http_origin(b"https://example.test"), Some(true));
        assert_eq!(super::common_http_origin(b"http://a..example"), Some(false));
        assert_eq!(super::common_http_origin(b"https://a..example"), Some(false));
        assert_eq!(super::common_http_origin(b"http://1.2.3.4"), None);
        assert_eq!(super::common_http_origin(b"https://example.test:9"), None);
    }

    #[test]
    fn serialized_origin_scanners_validate_each_character_class() {
        for byte in u8::MIN..=u8::MAX {
            assert_eq!(
                super::valid_domain_label(&[byte]),
                byte.is_ascii_lowercase() || byte.is_ascii_digit()
            );
            assert_eq!(
                super::parse_serialized_port(&[byte], b"https"),
                byte.is_ascii_digit().then(|| u16::from(byte - b'0'))
            );
        }
        for (scheme, valid) in [
            (b"http://host".as_slice(), true),
            (b"h1+.-://host", true),
            (b"1http://host", false),
            (b"x!://host", false),
            (b"x_://host", false),
            (b"://host", false),
            (b"x:", false),
        ] {
            assert_eq!(super::split_scheme(scheme).is_some(), valid, "{scheme:?}");
        }
        for (label, valid) in [
            (b"a".as_slice(), true),
            (b"z".as_slice(), true),
            (b"9".as_slice(), true),
            (b"-a".as_slice(), false),
            (b"a-".as_slice(), false),
            (b"@".as_slice(), false),
            (b"{".as_slice(), false),
        ] {
            assert_eq!(super::valid_domain_label(label), valid, "{label:?}");
        }
        assert!(super::valid_domain_label(&[b'a'; 63]));
        assert!(!super::valid_domain_label(&[b'a'; 64]));
        for label in [b"0".as_slice(), b"255", b"256", b"999", b"0001", b"9999", b"a", b""] {
            let common = label
                .iter()
                .fold(u8::MAX, |common, byte| common & super::BYTE_CLASS[usize::from(*byte)]);
            let (numeric, ipv4, domain) = super::parsed_label_classes(label, common);
            assert_eq!(numeric, !label.is_empty() && label.iter().all(u8::is_ascii_digit));
            let expected = match label {
                b"0" => Some(0),
                b"255" => Some(255),
                _ => None,
            };
            assert_eq!(ipv4, expected, "{label:?}");
            assert_eq!(domain, !label.is_empty());
        }
        for bytes in [b"".as_slice(), b"[::1]", b"::g", b"::\xff", b"0000::1", b"::FFFF"] {
            assert!(super::parse_serialized_ipv6(bytes).is_none(), "{bytes:?}");
        }
        for address in [std::net::Ipv6Addr::LOCALHOST, std::net::Ipv6Addr::UNSPECIFIED] {
            assert_eq!(super::parse_serialized_ipv6(address.to_string().as_bytes()), Some(address));
        }
        assert!(super::parse_serialized_host(b"").is_none());
        assert!(super::parse_serialized_host(&[b'a'; 254]).is_none());
        let host = [vec![b'a'; 63], vec![b'b'; 63], vec![b'c'; 63], vec![b'd'; 62]].join(&b'.');
        assert_eq!(host.len(), 254);
        assert!(super::parse_serialized_host(&host).is_none());
        assert!(super::parse_serialized_host(b"999.1.1.1").is_none());
        assert!(super::parse_serialized_host(b"1.2.3.4").is_some());
        for authority in [b"host@bad".as_slice(), b"host@9", b"host:1:2", b"[::1]x", b"[::1]:bad"] {
            assert!(super::parse_serialized_authority(authority, b"https").is_none(), "{authority:?}");
        }
        for authority in [b"[::1]".as_slice(), b"[::1]:9"] {
            assert!(super::parse_serialized_authority(authority, b"https").is_some(), "{authority:?}");
        }
        assert_eq!(super::parse_serialized_port(b"9", b"https"), Some(9));
    }
    use super::{
        AccessControlAllowOrigin, AccessControlAllowOriginOwned, OriginKind, ParsedOrigin, common_http_origin, semantic_str, split_scheme,
        valid_domain_label, valid_h16_sequence, visible_ascii_str,
    };
    use crate::headers::cors::test_map::TestMap;
    use crate::{DecodeErrorKind, FieldName, FieldValue};

    fn label_classes(label: &[u8], common: u8) -> (bool, bool, bool) {
        let (numeric, octet, domain) = super::parsed_label_classes(label, common);
        (numeric, octet.is_some(), domain)
    }

    fn valid_serialized_origin(origin: &[u8]) -> bool {
        super::parse_serialized_origin(origin).is_some()
    }

    fn valid_serialized_authority(authority: &[u8], scheme: &[u8]) -> bool {
        super::parse_serialized_authority(authority, scheme).is_some()
    }

    fn valid_serialized_host(host: &[u8]) -> bool {
        super::parse_serialized_host(host).is_some()
    }

    fn valid_serialized_ipv6(address: &[u8]) -> bool {
        super::parse_serialized_ipv6(address).is_some()
    }

    fn valid_serialized_port(port: &[u8], scheme: &[u8]) -> bool {
        super::parse_serialized_port(port, scheme).is_some()
    }

    fn valid_serialized_port_suffix(suffix: &[u8], scheme: &[u8]) -> bool {
        super::parse_serialized_port_suffix(suffix, scheme).is_some()
    }

    #[test]
    fn constructors_accessors_display_and_header_paths_preserve_wire_values() {
        let wildcard = AccessControlAllowOriginOwned::wildcard();
        assert!(wildcard.is_wildcard());
        assert!(!wildcard.is_null());
        assert_eq!(wildcard.origin().expect("origin accessor"), None);
        assert_eq!(wildcard.to_str().expect("wildcard text"), "*");

        let null = AccessControlAllowOriginOwned::null();
        assert!(!null.is_wildcard());
        assert!(null.is_null());
        assert_eq!(null.origin().expect("origin accessor"), None);
        assert_eq!(null.to_string(), "null");

        let origin = AccessControlAllowOriginOwned::from_origin("https://example.com").expect("origin");
        assert_eq!(origin.origin().expect("serialized origin"), Some("https://example.com"));
        assert_eq!(origin.to_str().expect("origin text"), "https://example.com");
        assert_eq!(origin.to_string(), "https://example.com");
        assert!(format!("{origin:?}").contains("Origin"));
        assert_eq!(origin.into_field_value(), "https://example.com");

        AccessControlAllowOriginOwned::from_origin("*").expect_err("wildcard is not an origin");
        AccessControlAllowOriginOwned::from_origin("null").expect_err("null is not an origin");
        let framed_null = AccessControlAllowOriginOwned::try_from(String::from(" null ")).expect("owned null");
        assert!(framed_null.is_null());
        assert_eq!(framed_null.to_str().expect("null text"), "null");
        assert_eq!(
            AccessControlAllowOriginOwned::try_from(FieldValue::from_static(" https://example.com "))
                .expect("field origin")
                .origin()
                .expect("origin accessor"),
            Some("https://example.com")
        );

        let source = TestMap::new(
            &FieldName::AccessControlAllowOrigin,
            vec![FieldValue::from_static(" https://example.com ")],
        );
        let view = AccessControlAllowOrigin::view(&source)
            .expect("valid origin view")
            .expect("present");
        assert!(!view.is_wildcard());
        assert!(!view.is_null());
        assert_eq!(view.origin(), Some("https://example.com"));
        assert_eq!(view.as_str(), "https://example.com");
        assert_eq!(view.as_field_value(), " https://example.com ");
        assert!(format!("{view:?}").contains("Origin"));

        let owned = AccessControlAllowOrigin::owned(&source)
            .expect("valid owned origin")
            .expect("present");
        let mut sink = TestMap::new(&FieldName::Accept, Vec::new());
        AccessControlAllowOrigin::insert(&mut sink, owned).expect("insert origin");
        assert_eq!(sink.name, &FieldName::AccessControlAllowOrigin);
        assert_eq!(sink.values, source.values);

        let wildcard_source = TestMap::new(&FieldName::AccessControlAllowOrigin, vec![FieldValue::from_static("*")]);
        assert!(
            AccessControlAllowOrigin::view(&wildcard_source)
                .expect("wildcard view")
                .expect("present")
                .is_wildcard()
        );
        assert_eq!(
            AccessControlAllowOrigin::view(&wildcard_source)
                .expect("wildcard view")
                .expect("present")
                .origin(),
            None
        );
        let null_source = TestMap::new(&FieldName::AccessControlAllowOrigin, vec![FieldValue::from_static("null")]);
        assert!(
            AccessControlAllowOrigin::view(&null_source)
                .expect("null view")
                .expect("present")
                .is_null()
        );

        let absent = TestMap::new(&FieldName::Accept, Vec::new());
        assert!(AccessControlAllowOrigin::view(&absent).expect("absent").is_none());
        assert!(AccessControlAllowOrigin::owned(&absent).expect("absent").is_none());
    }

    #[test]
    fn serialized_origin_validation_accepts_canonical_host_forms_and_ports() {
        for origin in [
            "http://example.com",
            "https://example.com.",
            "https://sub-domain.example",
            "https://127.0.0.1",
            "https://[2001:db8::1]",
            "https://[::1]:8443",
            "https://[2001::1:0:0:1:1]",
            "https://[2001:db8:0:1:2:3:4:5]",
            "https://[::ffff:c000:280]",
            "ftp://example.com:22",
            "ws://example.com:8080",
            "wss://example.com:8443",
        ] {
            assert!(valid_serialized_origin(origin.as_bytes()), "{origin}");
            assert!(AccessControlAllowOriginOwned::from_origin(origin).is_ok(), "{origin}");
        }

        // The `http`/`https` recognizer shortcuts the general authority rules,
        // so every answer it commits to must match what those rules decide.
        if !cfg!(miri) {
            let alphabet = b"a0-.:[]_A%";
            for first in alphabet {
                for second in alphabet {
                    for third in alphabet {
                        let mut origin = b"https://".to_vec();
                        origin.extend_from_slice(&[*first, *second, *third]);
                        let Some(recognized) = common_http_origin(&origin) else {
                            continue;
                        };
                        let general =
                            split_scheme(&origin).is_some_and(|(scheme, authority)| valid_serialized_authority(authority, scheme));
                        assert_eq!(
                            recognized,
                            general,
                            "{:?}",
                            str::from_utf8(&origin).expect("the alphabet is ASCII only")
                        );
                    }
                }
            }
        }

        assert_eq!(common_http_origin(b"https://example.com"), Some(true));
        assert_eq!(common_http_origin(b"https://127.0.0.1"), None);
        assert_eq!(common_http_origin(b"custom://example.com"), None);
        assert_eq!(
            split_scheme(b"custom+v1://host"),
            Some((b"custom+v1".as_slice(), b"host".as_slice()))
        );
        assert!(valid_domain_label(b"example"));
        assert!(!valid_domain_label(b""));
        assert!(valid_serialized_authority(b"example.com", b"https"));
        assert!(valid_serialized_port_suffix(b"", b"https"));
        assert!(valid_serialized_port_suffix(b":8443", b"https"));
        assert!(valid_serialized_port(b"8443", b"https"));
        assert!(valid_serialized_port(b"80", b"custom"));
        assert!(valid_serialized_host(b"127.0.0.1"));
        assert!(valid_serialized_ipv6(b"2001:db8::1"));
        assert!(valid_serialized_ipv6(b"2001:db8:1:2:3:4:5:6"));
        assert_eq!(valid_h16_sequence(b"2001:db8"), Some(2));
        assert_eq!(valid_h16_sequence(b""), Some(0));

        let classes = label_classes(b"255", super::CLASS_DIGIT | super::CLASS_DOMAIN);
        assert_eq!(classes, (true, true, true));
    }

    #[test]
    fn serialized_origin_validation_rejects_noncanonical_and_malformed_forms() {
        for origin in [
            "",
            "*",
            "null",
            "HTTPS://example.com",
            "1http://example.com",
            "http:/example.com",
            "http://",
            "http://example.com/path",
            "http://example.com?query",
            "http://user@example.com",
            "http://-example.com",
            "http://example-.com",
            "http://example..com",
            "http://999.1.1.1",
            "http://01.2.3.4",
            "http://1.2.3",
            "http://example.com:80",
            "https://example.com:443",
            "ftp://example.com:21",
            "custom+v1://host:80",
            "https://example.com:",
            "https://example.com:0001",
            "https://example.com:65536",
            "https://example.com:port",
            "https://example.com:1:2",
            "https://[2001:0db8::1]",
            "https://[2001:db8:0:0:1:2:3:4]",
            "https://[2001:0:0:1::1:1]",
            "https://[2001:db8:0::1]",
            "https://[2001::db8::1]",
            "https://[2001:db8:1:2:3:4:5:6:7]",
            "https://[2001:db8::1",
            "https://[2001:db8::1]suffix",
        ] {
            assert!(!valid_serialized_origin(origin.as_bytes()), "{origin}");
        }

        assert_eq!(common_http_origin(b"https://"), Some(false));
        assert_eq!(common_http_origin(b"https://bad_host"), Some(false));
        assert_eq!(split_scheme(b"Nope://host"), None);
        assert_eq!(split_scheme(b"http:/host"), None);
        assert!(!valid_serialized_authority(b"", b"https"));
        assert!(!valid_serialized_authority(b"host/path", b"https"));
        assert!(!valid_serialized_authority(b"[::1]/", b"https"));
        assert!(!valid_serialized_port_suffix(b"suffix", b"https"));
        assert!(!valid_serialized_port(b"", b"https"));
        assert!(!valid_serialized_port(b"01", b"https"));
        assert!(!valid_serialized_port(b"65536", b"https"));
        assert!(!valid_serialized_port(b"x", b"https"));
        assert!(!valid_serialized_host(b""));
        assert!(valid_serialized_host(b"example.com."));
        assert!(!valid_serialized_host(b"1.2.3"));
        assert!(!valid_serialized_ipv6(b""));
        assert!(!valid_serialized_ipv6(b"xyz"));
        assert!(!valid_serialized_ipv6(b"1::2::3"));
        assert_eq!(valid_h16_sequence(b"0001"), None);
        assert_eq!(valid_h16_sequence(b"12345"), None);
        assert_eq!(valid_h16_sequence(b"1::2"), None);
        assert!(!valid_serialized_ipv6(b"2001::0db8"));
        assert_eq!(label_classes(b"", super::CLASS_DIGIT | super::CLASS_DOMAIN), (false, false, false));

        let error = AccessControlAllowOriginOwned::try_from(String::from("bad\norigin")).expect_err("invalid field bytes");
        assert_eq!(error.kind(), DecodeErrorKind::InvalidSyntax);
        assert_eq!(
            AccessControlAllowOriginOwned::try_from("bad\norigin")
                .expect_err("invalid borrowed field bytes")
                .kind(),
            DecodeErrorKind::InvalidSyntax
        );
        assert_eq!(
            AccessControlAllowOriginOwned::try_from("not-an-origin")
                .expect_err("invalid visible origin")
                .kind(),
            DecodeErrorKind::InvalidSyntax
        );
        let duplicate = TestMap::new(
            &FieldName::AccessControlAllowOrigin,
            vec![
                FieldValue::from_static("https://one.example"),
                FieldValue::from_static("https://two.example"),
            ],
        );
        assert_eq!(
            AccessControlAllowOrigin::view(&duplicate).expect_err("singleton header").kind(),
            DecodeErrorKind::UnexpectedMultipleValues
        );
    }

    #[test]
    fn semantic_accessors_revalidate_private_metadata() {
        let out_of_bounds = AccessControlAllowOriginOwned {
            value: FieldValue::from_static("x"),
            parsed: ParsedOrigin {
                start: 2,
                end: 3,
                kind: OriginKind::Origin(super::parse_serialized_origin(b"https://example.com").unwrap()),
            },
        };
        assert_eq!(
            out_of_bounds.origin().expect_err("metadata range").kind(),
            DecodeErrorKind::InvalidSyntax
        );

        let invalid_utf8 = FieldValue::from_bytes([0xff]).expect("non-ASCII field value byte is permitted");
        assert_eq!(
            super::parse_allow_origin_value(invalid_utf8.as_field_value_ref())
                .expect_err("invalid UTF-8 origin")
                .kind(),
            DecodeErrorKind::InvalidUtf8
        );
        let invalid_utf8 = AccessControlAllowOriginOwned {
            value: invalid_utf8,
            parsed: ParsedOrigin {
                start: 0,
                end: 1,
                kind: OriginKind::Origin(super::parse_serialized_origin(b"https://example.com").unwrap()),
            },
        };
        assert_eq!(
            invalid_utf8.to_str().expect_err("invalid UTF-8 metadata").kind(),
            DecodeErrorKind::InvalidUtf8
        );

        let value = FieldValue::from_static("visible");
        assert_eq!(visible_ascii_str(value.as_field_value_ref(), 0..7), Some("visible"));
        assert_eq!(visible_ascii_str(value.as_field_value_ref(), 9..10), None);
        assert_eq!(
            semantic_str(&FieldName::AccessControlAllowOrigin, b"value", 0..5).expect("semantic text"),
            "value"
        );
    }

    #[test]
    fn owned_decode_preserves_shared_storage_and_validates_cardinality() {
        use crate::source::{FieldLines, FieldSource};

        struct BorrowedSource<'a>(&'a [u8]);

        impl FieldSource for BorrowedSource<'_> {
            fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
                (name == &FieldName::AccessControlAllowOrigin).then(|| FieldLines::single(name, self.0))
            }
        }

        let long_origin = format!("https://{}.example.test", "a".repeat(60));
        assert!(long_origin.len() > 64);

        // Shared storage from a stored FieldValue slice must be reused without copying.
        let shared_value = FieldValue::try_from(long_origin.clone()).unwrap();
        let original_ptr = shared_value.as_bytes().as_ptr();
        let shared_map = TestMap::new(&FieldName::AccessControlAllowOrigin, vec![shared_value]);
        let decoded = AccessControlAllowOrigin::owned(&shared_map).unwrap().unwrap();
        assert_eq!(decoded.as_field_value().as_bytes().as_ptr(), original_ptr);
        assert_eq!(decoded.to_str().unwrap(), long_origin);

        // Genuinely borrowed source must still produce an equal owned value.
        let borrowed_decoded = AccessControlAllowOrigin::owned(&BorrowedSource(long_origin.as_bytes()))
            .unwrap()
            .unwrap();
        assert_eq!(borrowed_decoded.to_str().unwrap(), long_origin);

        // Malformed input and multiple lines must still fail cleanly.
        assert_eq!(
            AccessControlAllowOrigin::owned(&BorrowedSource(b"not-an-origin"))
                .unwrap_err()
                .kind(),
            DecodeErrorKind::InvalidSyntax
        );
        let duplicate = TestMap::new(
            &FieldName::AccessControlAllowOrigin,
            vec![
                FieldValue::from_static("https://one.example"),
                FieldValue::from_static("https://two.example"),
            ],
        );
        assert_eq!(
            AccessControlAllowOrigin::owned(&duplicate).unwrap_err().kind(),
            DecodeErrorKind::UnexpectedMultipleValues
        );
    }

    #[test]
    fn from_parts_formats_inline_boundary_domains_with_and_without_default_ports() {
        use super::{AccessControlAllowOriginKind, OriginHost, OriginScheme};

        // 56-byte domain under https produces a 64-byte wire value with no retained port.
        let domain_text = format!("{}.example", "a".repeat(48));
        assert_eq!(domain_text.len(), 56);
        let parsed = AccessControlAllowOriginOwned::from_origin(format!("https://{domain_text}")).unwrap();
        let AccessControlAllowOriginKind::Origin(origin) = parsed.kind() else {
            panic!("expected serialized origin");
        };
        let OriginHost::Domain(domain) = origin.host() else {
            panic!("expected domain host");
        };

        let omitted_default =
            AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, OriginHost::Domain(domain), Some(443)).unwrap();
        assert_eq!(omitted_default.as_field_value().as_bytes().len(), 64);
        assert_eq!(omitted_default.to_str().unwrap(), format!("https://{domain_text}"));

        let explicit_port = AccessControlAllowOriginOwned::from_parts(OriginScheme::Https, OriginHost::Domain(domain), Some(8443)).unwrap();
        assert_eq!(explicit_port.to_str().unwrap(), format!("https://{domain_text}:8443"));
    }

    #[test]
    fn debug_redacts_retained_origin_port_when_sensitive() {
        let mut plain_value = FieldValue::from_static("https://example.test:49151");
        let plain_map = TestMap::new(&FieldName::AccessControlAllowOrigin, vec![plain_value.clone()]);
        let plain_view = AccessControlAllowOrigin::view(&plain_map).unwrap().unwrap();
        let plain_owned = AccessControlAllowOrigin::owned(&plain_map).unwrap().unwrap();
        assert!(format!("{plain_view:?}").contains("49151"));
        assert!(format!("{plain_owned:?}").contains("49151"));

        plain_value.set_sensitive(true);
        let sensitive_map = TestMap::new(&FieldName::AccessControlAllowOrigin, vec![plain_value]);
        let sensitive_view = AccessControlAllowOrigin::view(&sensitive_map).unwrap().unwrap();
        let sensitive_owned = AccessControlAllowOrigin::owned(&sensitive_map).unwrap().unwrap();
        let sensitive_view_debug = format!("{sensitive_view:?}");
        let sensitive_owned_debug = format!("{sensitive_owned:?}");
        assert!(!sensitive_view_debug.contains("49151"));
        assert!(sensitive_view_debug.contains("redacted"));
        assert!(!sensitive_owned_debug.contains("49151"));
        assert!(sensitive_owned_debug.contains("redacted"));
    }
}
