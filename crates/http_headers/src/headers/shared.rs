// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cross-family blanket trait implementations and small parsing helpers
//! reused by more than one header family.

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
use std::fmt;
#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-cors",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
use std::str;
#[cfg(any(
    test,
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-websocket",
))]
use std::{mem, slice};

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
use super::*;
#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
use crate::FieldValue;
#[cfg(any(
    test,
    feature = "headers-cors",
    feature = "headers-negotiation",
    feature = "headers-security",
    feature = "headers-websocket",
))]
use crate::FieldValueRef;
#[cfg(any(test, feature = "headers-security", feature = "headers-websocket",))]
use crate::sink::EncodedValues;
#[cfg(any(
    test,
    feature = "headers-authorization",
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
use crate::{DecodeError, DecodeErrorKind, FieldName};

#[cfg(any(
    test,
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-websocket",
))]
#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) enum FieldLinesIter {
    #[cfg(any(test, feature = "headers-security", feature = "headers-set-cookie", feature = "headers-websocket",))]
    Empty,
    One(FieldValue),
    Many(Vec<FieldValue>),
}

#[cfg(any(
    test,
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-websocket",
))]
impl FieldLinesIter {
    #[cfg(any(test, feature = "headers-security", feature = "headers-set-cookie", feature = "headers-websocket",))]
    pub(super) const fn empty() -> Self {
        Self::Empty
    }

    #[cfg(any(test, feature = "headers-range", feature = "headers-security", feature = "headers-websocket",))]
    pub(super) const fn one(value: FieldValue) -> Self {
        Self::One(value)
    }

    pub(super) fn push(&mut self, value: FieldValue) {
        match self {
            #[cfg(any(test, feature = "headers-security", feature = "headers-set-cookie", feature = "headers-websocket",))]
            Self::Empty => *self = Self::One(value),
            Self::One(first) => {
                // #[gamma::skip(literal.str_to_xyzzy, tag = "equivalent", reason = "mem::replace returns the original first value; this temporary replacement is immediately overwritten by Many and never read")]
                let first = mem::replace(first, FieldValue::from_static(""));
                *self = Self::Many(vec![first, value]);
            }
            Self::Many(values) => values.push(value),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub(super) fn iter(&self) -> slice::Iter<'_, FieldValue> {
        self.as_slice().iter()
    }

    #[cfg(any(test, feature = "headers-set-cookie"))]
    pub(super) fn iter_mut(&mut self) -> slice::IterMut<'_, FieldValue> {
        match self {
            Self::Empty => [].iter_mut(),
            Self::One(value) => slice::from_mut(value).iter_mut(),
            Self::Many(values) => values.iter_mut(),
        }
    }

    #[cfg(any(test, feature = "headers-set-cookie"))]
    pub(super) fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    #[cfg(any(test, feature = "headers-security", feature = "headers-websocket"))]
    pub(super) fn into_encoded(self) -> EncodedValues {
        match self {
            Self::Empty => EncodedValues::new(),
            Self::One(value) => EncodedValues::single(value),
            Self::Many(values) => EncodedValues::from_vec(values),
        }
    }

    fn as_slice(&self) -> &[FieldValue] {
        match self {
            #[cfg(any(test, feature = "headers-security", feature = "headers-set-cookie", feature = "headers-websocket",))]
            Self::Empty => &[],
            Self::One(value) => slice::from_ref(value),
            Self::Many(values) => values,
        }
    }
}

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
macro_rules! impl_from_str {
    ($($(#[$meta:meta])* ($owned:ty, $descriptor:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl std::str::FromStr for $owned {
                type Err = DecodeError;

                #[inline(always)]
                fn from_str(value: &str) -> Result<Self, Self::Err> {
                    parse_field_value(<$descriptor as crate::Field>::name(), value)
                        .and_then(Self::try_from)
                }
            }
        )+
    };
}

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
macro_rules! impl_ascii_display {
    ($($(#[$meta:meta])* ($owned:ty, $descriptor:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl std::fmt::Display for $owned {
                #[inline(always)]
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    let value = <$descriptor as crate::SingleValueField>::as_field_value(self);
                    fmt_ascii_value(value, f)
                }
            }
        )+
    };
}

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
macro_rules! impl_field_value_conversion {
    ($owned:ty, |$value:ident| $field_value:expr) => {
        impl From<$owned> for $crate::FieldValue {
            #[inline]
            fn from($value: $owned) -> Self {
                $field_value
            }
        }
    };
}

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
pub(super) use impl_field_value_conversion;

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
macro_rules! impl_string_conversions {
    ($owned:ty, $name:expr, $invalid:path, $input:ident) => {
        impl TryFrom<&str> for $owned {
            type Error = $crate::DecodeError;

            fn try_from($input: &str) -> Result<Self, Self::Error> {
                let value = $crate::FieldValue::from_str($input).map_err(|_invalid| $invalid($name))?;
                Self::try_from(value)
            }
        }

        impl TryFrom<String> for $owned {
            type Error = $crate::DecodeError;

            fn try_from($input: String) -> Result<Self, Self::Error> {
                let value = $crate::FieldValue::try_from($input).map_err(|_invalid| $invalid($name))?;
                Self::try_from(value)
            }
        }
    };
}

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
pub(super) use impl_string_conversions;

#[cfg(any(test, feature = "headers-security", feature = "headers-websocket"))]
macro_rules! impl_value_count_debug {
    ($($value:ty => $name:literal),+ $(,)?) => {
        $(
            impl std::fmt::Debug for $value {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.debug_struct($name)
                        .field("value_count", &self.values.len())
                        .finish()
                }
            }
        )+
    };
}

#[cfg(any(test, feature = "headers-security", feature = "headers-websocket"))]
pub(super) use impl_value_count_debug;

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
fn parse_field_value(name: &'static FieldName, value: &str) -> Result<FieldValue, DecodeError> {
    match FieldValue::from_str(value) {
        Ok(value) => Ok(value),
        Err(_invalid) => Err(invalid_syntax(name)),
    }
}

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
fn ascii_value(value: &FieldValue) -> Result<&str, fmt::Error> {
    match str::from_utf8(value.as_bytes()) {
        Ok(value) => Ok(value),
        Err(_invalid) => Err(fmt::Error),
    }
}

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
fn fmt_ascii_value(value: &FieldValue, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    ascii_value(value).and_then(|value| f.write_str(value))
}

#[cfg(any(
    test,
    feature = "headers-cors",
    feature = "headers-negotiation",
    feature = "headers-security",
    feature = "headers-websocket",
))]
pub(super) fn fmt_ascii_values<'a>(values: impl IntoIterator<Item = FieldValueRef<'a>>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let mut values = values.into_iter();
    if let Some(value) = values.next() {
        f.write_str(str::from_utf8(value.as_bytes()).map_err(|_invalid| fmt::Error)?)?;
    }
    for value in values {
        f.write_str(", ")?;
        f.write_str(str::from_utf8(value.as_bytes()).map_err(|_invalid| fmt::Error)?)?;
    }
    Ok(())
}

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
impl_from_str!(
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptOwned, Accept),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptEncodingOwned, AcceptEncoding),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptLanguageOwned, AcceptLanguage),
    #[cfg(any(test, feature = "headers-range"))]
    (AcceptRangesOwned, AcceptRanges),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowCredentialsOwned, AccessControlAllowCredentials),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowHeadersOwned, AccessControlAllowHeaders),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowMethodsOwned, AccessControlAllowMethods),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowOriginOwned, AccessControlAllowOrigin),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlExposeHeadersOwned, AccessControlExposeHeaders),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlMaxAgeOwned, AccessControlMaxAge),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlRequestHeadersOwned, AccessControlRequestHeaders),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlRequestMethodOwned, AccessControlRequestMethod),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AllowOwned, Allow),
    #[cfg(any(test, feature = "headers-cache-control"))]
    (CacheControlOwned, CacheControl),
    #[cfg(any(test, feature = "headers-range"))]
    (ContentRangeOwned, ContentRange),
    #[cfg(any(test, feature = "headers-security"))]
    (ContentSecurityPolicyOwned, ContentSecurityPolicy),
    #[cfg(any(test, feature = "headers-content-type"))]
    (ContentTypeOwned, ContentType),
    #[cfg(any(test, feature = "headers-etag"))]
    (ETagOwned, ETag),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (HostOwned, Host),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfMatchOwned, IfMatch),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfModifiedSinceOwned, IfModifiedSince),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfNoneMatchOwned, IfNoneMatch),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfRangeOwned, IfRange),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfUnmodifiedSinceOwned, IfUnmodifiedSince),
    #[cfg(any(test, feature = "headers-conditional"))]
    (LastModifiedOwned, LastModified),
    #[cfg(any(test, feature = "headers-location"))]
    (LocationOwned, Location),
    #[cfg(any(test, feature = "headers-range"))]
    (RangeOwned, Range),
    #[cfg(any(test, feature = "headers-security"))]
    (ReferrerPolicyOwned, ReferrerPolicy),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketAcceptOwned, SecWebSocketAccept),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketExtensionsOwned, SecWebSocketExtensions),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketKeyOwned, SecWebSocketKey),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketProtocolOwned, SecWebSocketProtocol),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketVersionOwned, SecWebSocketVersion),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (ServerOwned, Server),
    #[cfg(any(test, feature = "headers-security"))]
    (StrictTransportSecurityOwned, StrictTransportSecurity),
    #[cfg(any(test, feature = "headers-user-agent"))]
    (UserAgentOwned, UserAgent),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (VaryOwned, Vary),
    #[cfg(any(test, feature = "headers-security"))]
    (XContentTypeOptionsOwned, XContentTypeOptions),
);

#[cfg(any(
    test,
    feature = "headers-conditional",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
impl_ascii_display!(
    #[cfg(any(test, feature = "headers-range"))]
    (ContentRangeOwned, ContentRange),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (HostOwned, Host),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfModifiedSinceOwned, IfModifiedSince),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfUnmodifiedSinceOwned, IfUnmodifiedSince),
    #[cfg(any(test, feature = "headers-conditional"))]
    (LastModifiedOwned, LastModified),
    #[cfg(any(test, feature = "headers-range"))]
    (RangeOwned, Range),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketAcceptOwned, SecWebSocketAccept),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketKeyOwned, SecWebSocketKey),
    #[cfg(any(test, feature = "headers-security"))]
    (XContentTypeOptionsOwned, XContentTypeOptions),
);

#[cfg(any(test, feature = "headers-negotiation"))]
macro_rules! impl_ascii_values_display {
    ($($(#[$meta:meta])* $owned:ty),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl std::fmt::Display for $owned {
                #[inline]
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    fmt_ascii_values(self.values(), f)
                }
            }
        )+
    };
}

#[cfg(any(test, feature = "headers-negotiation"))]
impl_ascii_values_display!(
    #[cfg(any(test, feature = "headers-negotiation"))]
    AcceptEncodingOwned,
    #[cfg(any(test, feature = "headers-negotiation"))]
    AcceptLanguageOwned,
    #[cfg(any(test, feature = "headers-negotiation"))]
    AllowOwned,
    #[cfg(any(test, feature = "headers-negotiation"))]
    VaryOwned,
);

#[cfg(any(
    test,
    feature = "headers-authorization",
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
fn error(name: &'static FieldName, kind: DecodeErrorKind) -> DecodeError {
    DecodeError::new(name, kind)
}

#[cfg(any(
    test,
    feature = "headers-authorization",
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-user-agent",
    feature = "headers-websocket",
))]
pub(super) fn invalid_syntax(name: &'static FieldName) -> DecodeError {
    error(name, DecodeErrorKind::InvalidSyntax)
}

/// Trims leading and trailing optional whitespace (`' '` and `'\t'`).
#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
pub(super) fn trim_ows(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|byte| !matches!(byte, b' ' | b'\t')).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\t'))
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

#[cfg(any(test, feature = "headers-negotiation", feature = "headers-user-agent"))]
#[inline]
pub(super) fn has_non_ows(bytes: &[u8]) -> bool {
    match bytes.first() {
        // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "The matched first byte is already OWS, so rescanning it cannot make the non-OWS any predicate succeed")]
        Some(b' ' | b'\t') => bytes[1..].iter().any(|byte| !matches!(byte, b' ' | b'\t')),
        Some(_) => true,
        None => false,
    }
}

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
#[derive(Clone, Debug, Default)]
pub(super) struct WireBuf {
    bytes: smallvec::SmallVec<[u8; 64]>,
}

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
impl WireBuf {
    #[cfg(any(
        test,
        feature = "headers-cache-control",
        feature = "headers-negotiation",
        feature = "headers-range",
        feature = "headers-websocket",
    ))]
    #[inline]
    pub(super) const fn new() -> Self {
        Self {
            bytes: smallvec::SmallVec::new_const(),
        }
    }

    #[cfg(any(
        test,
        feature = "headers-cache-control",
        feature = "headers-content-type",
        feature = "headers-cors",
        feature = "headers-etag",
        feature = "headers-location",
        feature = "headers-negotiation",
        feature = "headers-range",
        feature = "headers-security",
    ))]
    #[inline]
    pub(super) fn with_capacity(capacity: usize) -> Self {
        let mut bytes = smallvec::SmallVec::new();
        if capacity > bytes.capacity() {
            bytes.reserve(capacity);
        }
        Self { bytes }
    }

    #[cfg(any(test, feature = "headers-cors", feature = "headers-location", feature = "headers-negotiation",))]
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.bytes.len()
    }

    #[cfg(any(
        test,
        feature = "headers-cache-control",
        feature = "headers-cors",
        feature = "headers-negotiation",
        feature = "headers-range",
    ))]
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    #[cfg(any(test, feature = "headers-location"))]
    #[inline]
    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn capacity(&self) -> usize {
        self.bytes.capacity()
    }

    #[cfg(any(test, feature = "headers-negotiation"))]
    #[inline]
    pub(super) fn reserve(&mut self, additional: usize) {
        if self.bytes.len().saturating_add(additional) > self.bytes.capacity() {
            self.bytes.reserve(additional);
        }
    }

    #[inline]
    pub(super) fn push(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    #[cfg(any(
        test,
        feature = "headers-cache-control",
        feature = "headers-cors",
        feature = "headers-etag",
        feature = "headers-location",
        feature = "headers-negotiation",
        feature = "headers-range",
        feature = "headers-security",
        feature = "headers-websocket",
    ))]
    #[inline]
    pub(super) fn push_bytes(&mut self, slice: &[u8]) {
        self.bytes.extend_from_slice(slice);
    }

    #[inline]
    pub(super) fn push_str(&mut self, text: &str) {
        self.bytes.extend_from_slice(text.as_bytes());
    }

    #[cfg(any(
        test,
        feature = "headers-cache-control",
        feature = "headers-cors",
        feature = "headers-negotiation",
        feature = "headers-range",
        feature = "headers-security",
        feature = "headers-websocket",
    ))]
    #[inline]
    pub(super) fn push_u64(&mut self, value: u64) {
        let mut buffer = itoa::Buffer::new();
        self.bytes.extend_from_slice(buffer.format(value).as_bytes());
    }

    /// Converts the buffer into a [`FieldValue`] without re-validating its bytes.
    ///
    /// Callers must already have established that the assembled bytes satisfy the
    /// HTTP field-value grammar; `FieldValue` checks this invariant only with
    /// `debug_assert!`. Use [`Self::into_field_value`] when the buffer still needs
    /// validation.
    #[cfg(any(
        test,
        feature = "headers-cache-control",
        feature = "headers-content-type",
        feature = "headers-cors",
        feature = "headers-etag",
        feature = "headers-negotiation",
        feature = "headers-range",
        feature = "headers-security",
        feature = "headers-websocket",
    ))]
    pub(super) fn into_validated_field_value(self, sensitive: bool) -> FieldValue {
        if self.bytes.spilled() {
            FieldValue::from_validated_owned_bytes(self.bytes.into_vec(), sensitive)
        } else {
            FieldValue::from_validated_bytes(&self.bytes, sensitive)
        }
    }

    #[cfg(any(
        test,
        feature = "headers-cache-control",
        feature = "headers-location",
        feature = "headers-negotiation",
        feature = "headers-range",
        feature = "headers-websocket",
    ))]
    pub(super) fn into_field_value(self, name: &'static FieldName, sensitive: bool) -> Result<FieldValue, DecodeError> {
        let value = if self.bytes.spilled() {
            FieldValue::try_from(self.bytes.into_vec())
        } else {
            FieldValue::from_bytes(&self.bytes)
        };
        value
            .map(|value| value.with_sensitive(sensitive))
            .map_err(|_invalid| invalid_syntax(name))
    }
}

/// Extracts the unqualified type name without generic arguments from `std::any::type_name`.
#[cfg(any(test, feature = "headers-conditional", feature = "headers-set-cookie"))]
pub(super) fn short_type_name(full: &'static str) -> &'static str {
    let without_generics = full.split_once('<').map_or(full, |(prefix, _)| prefix);
    without_generics.rsplit_once("::").map_or(without_generics, |(_, name)| name)
}

#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-content-type",
    feature = "headers-cors",
    feature = "headers-etag",
    feature = "headers-location",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-websocket",
))]
impl fmt::Write for WireBuf {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.push_str(s);
        Ok(())
    }
}

// External monomorphizations are integration-tested; LLVM also emits an uncallable template.
#[cfg(any(test, feature = "headers-cache-control", feature = "headers-range"))]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(super) fn normalized_comma_value<'a>(
    name: &'static FieldName,
    mut items: impl Iterator<Item = &'a [u8]>,
    sensitive: bool,
) -> Result<Option<FieldValue>, DecodeError> {
    normalized_comma_value_impl(name, &mut items, sensitive)
}

#[cfg(any(test, feature = "headers-cache-control", feature = "headers-range"))]
fn normalized_comma_value_impl(
    name: &'static FieldName,
    items: &mut dyn Iterator<Item = &[u8]>,
    sensitive: bool,
) -> Result<Option<FieldValue>, DecodeError> {
    let mut wire = WireBuf::new();
    for item in items {
        if item.is_empty() {
            continue;
        }
        if !wire.is_empty() {
            wire.push_bytes(b", ");
        }
        wire.push_bytes(item);
    }
    if wire.is_empty() {
        Ok(None)
    } else {
        wire.into_field_value(name, sensitive).map(Some)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "tests classify parser outcomes without needing successful values"
    )]

    use std::fmt;

    use super::{FieldLinesIter, WireBuf, ascii_value, has_non_ows, normalized_comma_value, trim_ows};
    use crate::{FieldName, FieldValue, FieldValueRef};

    struct DisplayValues<'a>(&'a [FieldValueRef<'a>]);

    impl fmt::Display for DisplayValues<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            super::fmt_ascii_values(self.0.iter().copied(), f)
        }
    }

    #[test]
    fn field_lines_cover_every_storage_shape() {
        let mut lines = FieldLinesIter::empty();
        assert!(lines.is_empty());
        assert_eq!(lines.len(), 0);
        assert!(lines.iter().next().is_none());
        assert!(lines.iter_mut().next().is_none());

        lines.push(FieldValue::from_static("a"));
        assert_eq!(lines.len(), 1);
        lines.iter_mut().next().expect("one value").set_sensitive(true);
        assert!(lines.iter().next().expect("one value").is_sensitive());

        lines.push(FieldValue::from_static("b"));
        lines.push(FieldValue::from_static("c"));
        assert_eq!(
            lines.iter().map(FieldValue::as_bytes).collect::<Vec<_>>(),
            [b"a".as_slice(), b"b".as_slice(), b"c".as_slice()]
        );
        assert_eq!(lines.into_encoded().len(), 3);

        assert_eq!(FieldLinesIter::one(FieldValue::from_static("x")).into_encoded().len(), 1);
        assert!(FieldLinesIter::empty().into_encoded().is_empty());
    }

    #[test]
    fn repeated_ascii_formatting_handles_empty_and_invalid_values() {
        assert_eq!(DisplayValues(&[]).to_string(), "");

        let invalid = [FieldValueRef::new(b"\xff")];
        let mut output = String::new();
        assert_eq!(
            fmt::write(&mut output, format_args!("{}", DisplayValues(&invalid))),
            Err(fmt::Error)
        );
        output.clear();
        let invalid_later = [FieldValueRef::new(b"valid"), FieldValueRef::new(b"\xff")];
        assert_eq!(
            fmt::write(&mut output, format_args!("{}", DisplayValues(&invalid_later))),
            Err(fmt::Error)
        );
        assert_eq!(output, "valid, ");
    }

    #[test]
    fn whitespace_and_normalization_helpers_cover_edges() {
        assert_eq!(trim_ows(b"\t  value \t"), b"value");
        assert_eq!(trim_ows(b" \t"), b"");
        assert!(has_non_ows(b"value"));
        assert!(has_non_ows(b" \tvalue"));
        assert!(!has_non_ows(b" \t"));
        assert!(!has_non_ows(b""));

        let normalized = normalized_comma_value(&FieldName::CacheControl, [b"".as_slice(), b"one", b"", b"two"].into_iter(), false)
            .expect("valid field bytes")
            .expect("nonempty normalized value");
        assert_eq!(normalized, "one, two");
        assert_eq!(
            normalized_comma_value(&FieldName::CacheControl, [b"".as_slice()].into_iter(), false),
            Ok(None)
        );

        let content_range = "bytes 0-1/2".parse::<super::ContentRangeOwned>().expect("valid range");
        assert_eq!(content_range.to_string(), "bytes 0-1/2");
        assert!("\n".parse::<super::ContentRangeOwned>().is_err());

        let opaque = FieldValue::try_from(vec![0xff]).expect("obs-text is valid field data");
        assert!(ascii_value(&opaque).is_err());
    }

    #[test]
    fn wire_buf_rejects_invalid_bytes_across_inline_and_spilled_storage() {
        let inline = WireBuf::with_capacity(64);
        assert!(!inline.bytes.spilled());
        assert_eq!(inline.capacity(), 64);

        let mut invalid_inline = WireBuf::new();
        invalid_inline.push(b'\n');
        assert!(!invalid_inline.bytes.spilled());
        assert!(invalid_inline.into_field_value(&FieldName::CacheControl, false).is_err());

        let mut invalid_spilled = WireBuf::with_capacity(80);
        assert!(invalid_spilled.bytes.spilled());
        assert!(invalid_spilled.capacity() >= 80);
        invalid_spilled.push_bytes(&[b'a'; 70]);
        invalid_spilled.push(b'\n');
        assert!(invalid_spilled.into_field_value(&FieldName::CacheControl, false).is_err());
    }

    #[test]
    fn short_type_name_strips_module_paths_and_generics() {
        assert_eq!(super::short_type_name("u8"), "u8");
        assert_eq!(super::short_type_name("http_headers::headers::IfRangeOwned"), "IfRangeOwned");
        assert_eq!(
            super::short_type_name("http_headers::headers::set_cookie::SetCookieIter<'_>"),
            "SetCookieIter"
        );
    }
}
