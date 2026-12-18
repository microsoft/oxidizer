// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Fluent APIs for creating response headers.

#[cfg(any(test, feature = "headers-cors"))]
use std::time::Duration;

#[cfg(any(test, feature = "headers-authorization", feature = "headers-location"))]
use crate::FieldValueRef;
#[cfg(any(test, feature = "headers-negotiation"))]
use crate::headers::{
    Accept, AcceptEncoding, AcceptEncodingOwned, AcceptEncodingView, AcceptLanguage, AcceptLanguageOwned, AcceptLanguageView, AcceptOwned,
    AcceptView, Allow, AllowOwned, AllowView, Host, HostOwned, HostView, Server, ServerOwned, ServerView, Vary, VaryOwned, VaryView,
};
#[cfg(any(test, feature = "headers-range"))]
use crate::headers::{
    AcceptRanges, AcceptRangesOwned, AcceptRangesView, ContentRange, ContentRangeOwned, ContentRangeView, Range, RangeOwned, RangeView,
};
#[cfg(any(test, feature = "headers-cors"))]
use crate::headers::{
    AccessControlAllowCredentials, AccessControlAllowCredentialsOwned, AccessControlAllowCredentialsView, AccessControlAllowHeaders,
    AccessControlAllowHeadersOwned, AccessControlAllowHeadersView, AccessControlAllowMethods, AccessControlAllowMethodsOwned,
    AccessControlAllowMethodsView, AccessControlAllowOrigin, AccessControlAllowOriginOwned, AccessControlAllowOriginView,
    AccessControlExposeHeaders, AccessControlExposeHeadersOwned, AccessControlExposeHeadersView, AccessControlMaxAge,
    AccessControlMaxAgeOwned, AccessControlRequestHeaders, AccessControlRequestHeadersOwned, AccessControlRequestHeadersView,
    AccessControlRequestMethod, AccessControlRequestMethodOwned, AccessControlRequestMethodView,
};
#[cfg(any(test, feature = "headers-authorization"))]
use crate::headers::{Authorization, AuthorizationOwned, AuthorizationView, Basic, Bearer};
#[cfg(any(test, feature = "headers-cache-control"))]
use crate::headers::{CacheControl, CacheControlBuilder, CacheControlOwned, CacheControlView};
#[cfg(any(test, feature = "headers-content-length"))]
use crate::headers::{ContentLength, ContentLengthOwned};
#[cfg(any(test, feature = "headers-security"))]
use crate::headers::{
    ContentSecurityPolicy, ContentSecurityPolicyOwned, ContentSecurityPolicyView, ReferrerPolicy, ReferrerPolicyOwned, ReferrerPolicyView,
    StrictTransportSecurity, StrictTransportSecurityOwned, StrictTransportSecurityView, XContentTypeOptions, XContentTypeOptionsOwned,
    XContentTypeOptionsView,
};
#[cfg(any(test, feature = "headers-content-type"))]
use crate::headers::{ContentType, ContentTypeOwned, ContentTypeView};
#[cfg(any(test, feature = "headers-etag"))]
use crate::headers::{ETag, ETagOwned, ETagView};
#[cfg(any(test, feature = "headers-conditional"))]
use crate::headers::{
    IfMatch, IfMatchOwned, IfMatchView, IfModifiedSince, IfModifiedSinceOwned, IfModifiedSinceView, IfNoneMatch, IfNoneMatchOwned,
    IfNoneMatchView, IfRange, IfRangeOwned, IfRangeView, IfUnmodifiedSince, IfUnmodifiedSinceOwned, IfUnmodifiedSinceView, LastModified,
    LastModifiedOwned, LastModifiedView,
};
#[cfg(any(test, feature = "headers-location"))]
use crate::headers::{Location, LocationOwned, LocationView};
#[cfg(any(test, feature = "headers-websocket"))]
use crate::headers::{
    SecWebSocketAccept, SecWebSocketAcceptOwned, SecWebSocketAcceptView, SecWebSocketExtensions, SecWebSocketExtensionsOwned,
    SecWebSocketExtensionsView, SecWebSocketKey, SecWebSocketKeyOwned, SecWebSocketKeyView, SecWebSocketProtocol,
    SecWebSocketProtocolOwned, SecWebSocketProtocolView, SecWebSocketVersion, SecWebSocketVersionOwned,
};
#[cfg(any(test, feature = "headers-set-cookie"))]
use crate::headers::{SetCookie, SetCookieOwned, SetCookieView};
#[cfg(any(test, feature = "headers-user-agent"))]
use crate::headers::{UserAgent, UserAgentOwned, UserAgentView};
#[cfg(any(test, feature = "headers-cors"))]
use crate::sink::InsertErrorKind;
#[cfg(any(test, feature = "headers-content-length", feature = "headers-cors"))]
use crate::sink::U64Encoder;
#[cfg(any(
    test,
    feature = "headers-cache-control",
    feature = "headers-conditional",
    feature = "headers-cors",
    feature = "headers-negotiation",
    feature = "headers-range",
    feature = "headers-security",
    feature = "headers-set-cookie",
    feature = "headers-websocket",
))]
use crate::sink::ValueRefsEncoder;
use crate::sink::{FieldSink, InsertError};
use crate::source::FieldSource;
use crate::{DecodeError, DecodeMode, Field, FieldName};

macro_rules! built_in_fields {
    ($macro:ident) => {
        $macro! {
            #[cfg(any(test, feature = "headers-cache-control"))]
            (CacheControlOwned, CacheControl),
            #[cfg(any(test, feature = "headers-negotiation"))]
            (AcceptOwned, Accept),
            #[cfg(any(test, feature = "headers-negotiation"))]
            (AcceptEncodingOwned, AcceptEncoding),
            #[cfg(any(test, feature = "headers-negotiation"))]
            (AcceptLanguageOwned, AcceptLanguage),
            #[cfg(any(test, feature = "headers-negotiation"))]
            (AllowOwned, Allow),
            #[cfg(any(test, feature = "headers-negotiation"))]
            (HostOwned, Host),
            #[cfg(any(test, feature = "headers-negotiation"))]
            (ServerOwned, Server),
            #[cfg(any(test, feature = "headers-negotiation"))]
            (VaryOwned, Vary),
            #[cfg(any(test, feature = "headers-range"))]
            (AcceptRangesOwned, AcceptRanges),
            #[cfg(any(test, feature = "headers-range"))]
            (ContentRangeOwned, ContentRange),
            #[cfg(any(test, feature = "headers-range"))]
            (RangeOwned, Range),
            #[cfg(any(test, feature = "headers-etag"))]
            (ETagOwned, ETag),
            #[cfg(any(test, feature = "headers-location"))]
            (LocationOwned, Location),
            #[cfg(any(test, feature = "headers-user-agent"))]
            (UserAgentOwned, UserAgent),
            #[cfg(any(test, feature = "headers-content-type"))]
            (ContentTypeOwned, ContentType),
            #[cfg(any(test, feature = "headers-conditional"))]
            (IfMatchOwned, IfMatch),
            #[cfg(any(test, feature = "headers-conditional"))]
            (IfNoneMatchOwned, IfNoneMatch),
            #[cfg(any(test, feature = "headers-conditional"))]
            (IfModifiedSinceOwned, IfModifiedSince),
            #[cfg(any(test, feature = "headers-conditional"))]
            (IfUnmodifiedSinceOwned, IfUnmodifiedSince),
            #[cfg(any(test, feature = "headers-conditional"))]
            (IfRangeOwned, IfRange),
            #[cfg(any(test, feature = "headers-conditional"))]
            (LastModifiedOwned, LastModified),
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
            #[cfg(any(test, feature = "headers-security"))]
            (ContentSecurityPolicyOwned, ContentSecurityPolicy),
            #[cfg(any(test, feature = "headers-security"))]
            (ReferrerPolicyOwned, ReferrerPolicy),
            #[cfg(any(test, feature = "headers-security"))]
            (StrictTransportSecurityOwned, StrictTransportSecurity),
            #[cfg(any(test, feature = "headers-security"))]
            (XContentTypeOptionsOwned, XContentTypeOptions),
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
            #[cfg(any(test, feature = "headers-authorization"))]
            (AuthorizationOwned<Basic>, Authorization<Basic>),
            #[cfg(any(test, feature = "headers-authorization"))]
            (AuthorizationOwned<Bearer>, Authorization<Bearer>),
            #[cfg(any(test, feature = "headers-set-cookie"))]
            (SetCookieOwned, SetCookie),
            #[cfg(any(test, feature = "headers-content-length"))]
            (ContentLengthOwned, ContentLength),
        }
    };
}

macro_rules! insert_owned {
    ($($(#[$meta:meta])* ($owned:ty, $header:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl $owned {
                /// Replaces every field line for this value's header.
                ///
                /// # Errors
                ///
                /// Returns an error without changing the sink when encoding
                /// or storage fails.
                pub fn insert_into<S>(self, sink: &mut S) -> Result<(), InsertError>
                where
                    S: FieldSink + ?Sized,
                {
                    <$header as Field>::insert(sink, self)
                }
            }
        )+
    };
}

macro_rules! inherent_field_operations {
    ($($(#[$meta:meta])* ($owned:ty, $header:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl $header {
                /// Returns the canonical lowercase field name for this field.
                #[inline]
                #[must_use]
                pub fn name() -> &'static FieldName {
                    <Self as Field>::name()
                }

                /// Reads a borrowed typed view from `source`.
                ///
                /// # Errors
                ///
                /// Returns an error when a present field is malformed.
                #[inline]
                pub fn view<S>(
                    source: &S,
                ) -> Result<Option<<Self as Field>::View<'_>>, DecodeError>
                where
                    S: FieldSource + ?Sized,
                {
                    <Self as Field>::view(source)
                }

                /// Reads a borrowed typed view from `source` using `mode`.
                ///
                /// # Errors
                ///
                /// Returns an error when a present field is malformed under `mode`.
                #[inline]
                pub fn view_with<S>(
                    source: &S,
                    mode: DecodeMode,
                ) -> Result<Option<<Self as Field>::View<'_>>, DecodeError>
                where
                    S: FieldSource + ?Sized,
                {
                    <Self as Field>::view_with(source, mode)
                }

                /// Reads an independently owned field from `source`.
                ///
                /// # Errors
                ///
                /// Returns an error when a present field is malformed.
                #[inline]
                pub fn owned<S>(source: &S) -> Result<Option<$owned>, DecodeError>
                where
                    S: FieldSource + ?Sized,
                {
                    <Self as Field>::owned(source)
                }

                /// Reads an independently owned field from `source` using `mode`.
                ///
                /// # Errors
                ///
                /// Returns an error when a present field is malformed under `mode`.
                #[inline]
                pub fn owned_with<S>(
                    source: &S,
                    mode: DecodeMode,
                ) -> Result<Option<$owned>, DecodeError>
                where
                    S: FieldSource + ?Sized,
                {
                    <Self as Field>::owned_with(source, mode)
                }

                /// Inserts a field, replacing every existing value with that name.
                ///
                /// # Errors
                ///
                /// Returns an error without changing the sink when it cannot
                /// hold the encoded values.
                #[inline]
                pub fn insert<S>(sink: &mut S, value: $owned) -> Result<(), InsertError>
                where
                    S: FieldSink + ?Sized,
                {
                    <Self as Field>::insert(sink, value)
                }

                /// Removes every field value stored for this field.
                #[inline]
                pub fn remove<S>(sink: &mut S)
                where
                    S: FieldSink + ?Sized,
                {
                    <Self as Field>::remove(sink);
                }
            }
        )+
    };
}

built_in_fields!(insert_owned);
built_in_fields!(inherent_field_operations);

macro_rules! insert_field_view {
    ($($(#[$meta:meta])* ($view:ident, $header:ty, $method:ident)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl<'a> $view<'a> {
                /// Replaces every field line for this view's header.
                ///
                /// # Errors
                ///
                /// Returns an error without changing the sink when encoding
                /// or storage fails.
                pub fn insert_into<S>(self, sink: &mut S) -> Result<(), InsertError>
                where
                    S: FieldSink,
                {
                    let value = self.$method();
                    sink.set_encoded(<$header as Field>::name(), value)
                }
            }
        )+
    };
}

macro_rules! insert_values_view {
    ($($(#[$meta:meta])* ($view:ident, $header:ty, $method:ident)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl<'a> $view<'a> {
                /// Replaces every field line for this view's header.
                ///
                /// # Errors
                ///
                /// Returns an error without changing the sink when encoding
                /// or storage fails.
                pub fn insert_into<S>(self, sink: &mut S) -> Result<(), InsertError>
                where
                    S: FieldSink,
                {
                    sink.set_encoded(
                        <$header as Field>::name(),
                        ValueRefsEncoder::new(self.$method()),
                    )
                }
            }
        )+
    };
}

insert_field_view! {
    #[cfg(any(test, feature = "headers-content-type"))]
    (ContentTypeView, ContentType, as_field_value),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfModifiedSinceView, IfModifiedSince, as_field_value),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfUnmodifiedSinceView, IfUnmodifiedSince, as_field_value),
    #[cfg(any(test, feature = "headers-conditional"))]
    (LastModifiedView, LastModified, as_field_value),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfRangeView, IfRange, as_field_value),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowCredentialsView, AccessControlAllowCredentials, as_field_value),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowOriginView, AccessControlAllowOrigin, as_field_value),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlRequestMethodView, AccessControlRequestMethod, as_field_value),
    #[cfg(any(test, feature = "headers-range"))]
    (ContentRangeView, ContentRange, as_field_value),
    #[cfg(any(test, feature = "headers-range"))]
    (RangeView, Range, as_field_value),
    #[cfg(any(test, feature = "headers-security"))]
    (StrictTransportSecurityView, StrictTransportSecurity, as_field_value),
    #[cfg(any(test, feature = "headers-security"))]
    (XContentTypeOptionsView, XContentTypeOptions, as_field_value),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketAcceptView, SecWebSocketAccept, as_field_value),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketKeyView, SecWebSocketKey, as_field_value),
    #[cfg(any(test, feature = "headers-etag"))]
    (ETagView, ETag, field_value),
    #[cfg(any(test, feature = "headers-user-agent"))]
    (UserAgentView, UserAgent, field_value),
}

#[cfg(any(test, feature = "headers-authorization"))]
impl<Scheme> AuthorizationView<'_, Scheme> {
    /// Replaces `Authorization` from this borrowed view.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the sink when storage fails.
    pub fn insert_into<S>(self, sink: &mut S) -> Result<(), InsertError>
    where
        S: FieldSink,
        Authorization<Scheme>: Field,
    {
        sink.set_encoded(
            <Authorization<Scheme> as Field>::name(),
            FieldValueRef::new(self.as_field_value().as_bytes()).with_sensitive(true),
        )
    }
}

#[cfg(any(test, feature = "headers-location"))]
impl LocationView<'_> {
    /// Replaces `Location` and marks the inserted value as sensitive.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the sink when storage fails.
    pub fn insert_into<S>(self, sink: &mut S) -> Result<(), InsertError>
    where
        S: FieldSink,
    {
        sink.set_encoded(
            <Location as Field>::name(),
            FieldValueRef::new(self.as_bytes()).with_sensitive(true),
        )
    }
}

insert_values_view! {
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptView, Accept, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptEncodingView, AcceptEncoding, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AcceptLanguageView, AcceptLanguage, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (AllowView, Allow, values),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (VaryView, Vary, values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowHeadersView, AccessControlAllowHeaders, field_values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlAllowMethodsView, AccessControlAllowMethods, field_values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlExposeHeadersView, AccessControlExposeHeaders, field_values),
    #[cfg(any(test, feature = "headers-cors"))]
    (AccessControlRequestHeadersView, AccessControlRequestHeaders, field_values),
    #[cfg(any(test, feature = "headers-range"))]
    (AcceptRangesView, AcceptRanges, field_values),
    #[cfg(any(test, feature = "headers-cache-control"))]
    (CacheControlView, CacheControl, field_values),
    #[cfg(any(test, feature = "headers-security"))]
    (ContentSecurityPolicyView, ContentSecurityPolicy, field_values),
    #[cfg(any(test, feature = "headers-security"))]
    (ReferrerPolicyView, ReferrerPolicy, field_values),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketExtensionsView, SecWebSocketExtensions, field_values),
    #[cfg(any(test, feature = "headers-websocket"))]
    (SecWebSocketProtocolView, SecWebSocketProtocol, field_values),
}

insert_field_view! {
    #[cfg(any(test, feature = "headers-negotiation"))]
    (HostView, Host, as_field_value),
    #[cfg(any(test, feature = "headers-negotiation"))]
    (ServerView, Server, as_field_value),
}

#[cfg(any(test, feature = "headers-set-cookie"))]
impl SetCookieView<'_> {
    /// Replaces `Set-Cookie` and marks every inserted field line as sensitive.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the sink when storage fails.
    pub fn insert_into<S>(self, sink: &mut S) -> Result<(), InsertError>
    where
        S: FieldSink,
    {
        sink.set_encoded(
            <SetCookie as Field>::name(),
            ValueRefsEncoder::new(self.iter()).with_sensitive(true),
        )
    }
}

macro_rules! insert_conditional_tags {
    ($($(#[$meta:meta])* ($view:ident, $header:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            impl<'a> $view<'a> {
                /// Replaces every field line for this conditional view.
                ///
                /// # Errors
                ///
                /// Returns an error without changing the sink when storage
                /// fails.
                pub fn insert_into<S>(self, sink: &mut S) -> Result<(), InsertError>
                where
                    S: FieldSink,
                {
                    sink.set_encoded(
                        <$header as Field>::name(),
                        ValueRefsEncoder::new(self.field_values()),
                    )
                }
            }
        )+
    };
}

insert_conditional_tags! {
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfMatchView, IfMatch),
    #[cfg(any(test, feature = "headers-conditional"))]
    (IfNoneMatchView, IfNoneMatch),
}

macro_rules! response_methods {
    ($($(#[$meta:meta])* ($method:ident, $header:ty, $owned:ty)),+ $(,)?) => {
        $(
            $(#[$meta])*
            #[doc = concat!("Replaces `", stringify!($header), "` and continues the fluent chain.")]
            ///
            /// # Errors
            ///
            /// Returns an error without changing the sink when storage fails.
            fn $method(&mut self, value: $owned) -> Result<&mut Self, InsertError> {
                <$header as Field>::insert(self, value)?;
                Ok(self)
            }
        )+
    };
}

/// Fluent methods for creating headers in any [`FieldSink`].
///
/// These write-only conveniences construct response fields. Methods replace
/// the named header unless their name begins with `append_`.
///
/// # Examples
///
/// ```rust
/// # #[cfg(all(
/// #     feature = "http",
/// #     feature = "headers-content-length",
/// #     feature = "headers-content-type"
/// # ))]
/// # fn main() -> Result<(), http_headers::sink::InsertError> {
/// use http_headers::headers::ContentType;
/// use http_headers::sink::FieldSinkExt;
///
/// let mut headers = http::HeaderMap::new();
/// headers
///     .set_content_type(ContentType::json())?
///     .set_content_length(128)?;
/// # Ok::<(), http_headers::sink::InsertError>(())
/// # }
/// # #[cfg(not(all(
/// #     feature = "http",
/// #     feature = "headers-content-length",
/// #     feature = "headers-content-type"
/// # )))]
/// # fn main() {}
/// ```
pub trait FieldSinkExt: FieldSink + Sized {
    response_methods! {
        #[cfg(any(test, feature = "headers-negotiation"))]
        (set_accept, Accept, AcceptOwned),
        #[cfg(any(test, feature = "headers-negotiation"))]
        (set_accept_encoding, AcceptEncoding, AcceptEncodingOwned),
        #[cfg(any(test, feature = "headers-negotiation"))]
        (set_accept_language, AcceptLanguage, AcceptLanguageOwned),
        #[cfg(any(test, feature = "headers-negotiation"))]
        (set_allow, Allow, AllowOwned),
        #[cfg(any(test, feature = "headers-negotiation"))]
        (set_host, Host, HostOwned),
        #[cfg(any(test, feature = "headers-negotiation"))]
        (set_server, Server, ServerOwned),
        #[cfg(any(test, feature = "headers-negotiation"))]
        (set_vary, Vary, VaryOwned),
        #[cfg(any(test, feature = "headers-range"))]
        (set_accept_ranges, AcceptRanges, AcceptRangesOwned),
        #[cfg(any(test, feature = "headers-range"))]
        (set_content_range, ContentRange, ContentRangeOwned),
        #[cfg(any(test, feature = "headers-range"))]
        (set_range, Range, RangeOwned),
        #[cfg(any(test, feature = "headers-etag"))]
        (set_etag, ETag, ETagOwned),
        #[cfg(any(test, feature = "headers-location"))]
        (set_location, Location, LocationOwned),
        #[cfg(any(test, feature = "headers-user-agent"))]
        (set_user_agent, UserAgent, UserAgentOwned),
        #[cfg(any(test, feature = "headers-content-type"))]
        (set_content_type, ContentType, ContentTypeOwned),
        #[cfg(any(test, feature = "headers-conditional"))]
        (set_if_match, IfMatch, IfMatchOwned),
        #[cfg(any(test, feature = "headers-conditional"))]
        (set_if_none_match, IfNoneMatch, IfNoneMatchOwned),
        #[cfg(any(test, feature = "headers-conditional"))]
        (set_if_modified_since, IfModifiedSince, IfModifiedSinceOwned),
        #[cfg(any(test, feature = "headers-conditional"))]
        (set_if_unmodified_since, IfUnmodifiedSince, IfUnmodifiedSinceOwned),
        #[cfg(any(test, feature = "headers-conditional"))]
        (set_if_range, IfRange, IfRangeOwned),
        #[cfg(any(test, feature = "headers-conditional"))]
        (set_last_modified, LastModified, LastModifiedOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_allow_credentials, AccessControlAllowCredentials, AccessControlAllowCredentialsOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_allow_headers, AccessControlAllowHeaders, AccessControlAllowHeadersOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_allow_methods, AccessControlAllowMethods, AccessControlAllowMethodsOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_allow_origin, AccessControlAllowOrigin, AccessControlAllowOriginOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_expose_headers, AccessControlExposeHeaders, AccessControlExposeHeadersOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_max_age_value, AccessControlMaxAge, AccessControlMaxAgeOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_request_headers, AccessControlRequestHeaders, AccessControlRequestHeadersOwned),
        #[cfg(any(test, feature = "headers-cors"))]
        (set_access_control_request_method, AccessControlRequestMethod, AccessControlRequestMethodOwned),
        #[cfg(any(test, feature = "headers-security"))]
        (set_content_security_policy, ContentSecurityPolicy, ContentSecurityPolicyOwned),
        #[cfg(any(test, feature = "headers-security"))]
        (set_referrer_policy, ReferrerPolicy, ReferrerPolicyOwned),
        #[cfg(any(test, feature = "headers-security"))]
        (set_strict_transport_security, StrictTransportSecurity, StrictTransportSecurityOwned),
        #[cfg(any(test, feature = "headers-security"))]
        (set_x_content_type_options, XContentTypeOptions, XContentTypeOptionsOwned),
        #[cfg(any(test, feature = "headers-websocket"))]
        (set_sec_websocket_accept, SecWebSocketAccept, SecWebSocketAcceptOwned),
        #[cfg(any(test, feature = "headers-websocket"))]
        (set_sec_websocket_extensions, SecWebSocketExtensions, SecWebSocketExtensionsOwned),
        #[cfg(any(test, feature = "headers-websocket"))]
        (set_sec_websocket_key, SecWebSocketKey, SecWebSocketKeyOwned),
        #[cfg(any(test, feature = "headers-websocket"))]
        (set_sec_websocket_protocol, SecWebSocketProtocol, SecWebSocketProtocolOwned),
        #[cfg(any(test, feature = "headers-websocket"))]
        (set_sec_websocket_version, SecWebSocketVersion, SecWebSocketVersionOwned),
        #[cfg(any(test, feature = "headers-authorization"))]
        (set_basic_authorization, Authorization<Basic>, AuthorizationOwned<Basic>),
        #[cfg(any(test, feature = "headers-authorization"))]
        (set_bearer_authorization, Authorization<Bearer>, AuthorizationOwned<Bearer>),
        #[cfg(any(test, feature = "headers-set-cookie"))]
        (set_set_cookie, SetCookie, SetCookieOwned),
    }

    /// Replaces `Content-Length` from its semantic integer value.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the sink when storage fails.
    #[cfg(any(test, feature = "headers-content-length"))]
    fn set_content_length(&mut self, length: u64) -> Result<&mut Self, InsertError> {
        self.set_encoded(<ContentLength as Field>::name(), U64Encoder::new(length))?;
        Ok(self)
    }

    /// Replaces `Cache-Control` from a response cache policy.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the sink when the plan is invalid
    /// or storage fails.
    #[cfg(any(test, feature = "headers-cache-control"))]
    fn set_cache_control(&mut self, plan: CacheControlBuilder) -> Result<&mut Self, InsertError> {
        self.set_encoded(<CacheControl as Field>::name(), plan)?;
        Ok(self)
    }

    /// Replaces `Access-Control-Max-Age` from seconds.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the sink when storage fails.
    #[cfg(any(test, feature = "headers-cors"))]
    fn set_access_control_max_age(&mut self, seconds: u64) -> Result<&mut Self, InsertError> {
        self.set_encoded(<AccessControlMaxAge as Field>::name(), U64Encoder::new(seconds))?;
        Ok(self)
    }

    /// Replaces `Access-Control-Max-Age` from a whole-second duration.
    ///
    /// # Errors
    ///
    /// Returns [`InsertErrorKind::InvalidValue`] without changing the sink
    /// if the duration contains fractional seconds, or an error if storage fails.
    #[cfg(any(test, feature = "headers-cors"))]
    fn set_access_control_max_age_duration(&mut self, duration: Duration) -> Result<&mut Self, InsertError> {
        let value =
            AccessControlMaxAgeOwned::from_duration(duration).map_err(|_invalid| InsertError::new(InsertErrorKind::InvalidValue))?;
        self.set_access_control_max_age(value.seconds())
    }

    /// Appends the supplied `Set-Cookie` field lines.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the sink when storage fails.
    #[cfg(any(test, feature = "headers-set-cookie"))]
    fn append_set_cookie(&mut self, value: SetCookieOwned) -> Result<&mut Self, InsertError> {
        self.append_values(<SetCookie as Field>::name(), value.into_sensitive_encoded_values()?)?;
        Ok(self)
    }
}

impl<S> FieldSinkExt for S where S: FieldSink {}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::source::FieldLines;
    use crate::{FieldValue, TestSink};

    struct Source<'a> {
        name: &'static FieldName,
        values: &'a [FieldValue],
    }

    impl FieldSource for Source<'_> {
        fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
            (name == self.name).then(|| FieldLines::from_slice(name, self.values)).flatten()
        }
    }

    struct RejectSink {
        removed: bool,
    }

    impl FieldSource for RejectSink {
        fn lines(&self, _name: &'static FieldName) -> Option<FieldLines<'_>> {
            None
        }
    }

    impl FieldSink for RejectSink {
        fn set_values(&mut self, _name: &'static FieldName, _values: crate::sink::EncodedValues) -> Result<(), InsertError> {
            Err(InsertError::new(InsertErrorKind::CapacityExceeded))
        }

        fn append_values(&mut self, _name: &'static FieldName, _values: crate::sink::EncodedValues) -> Result<(), InsertError> {
            Err(InsertError::new(InsertErrorKind::CapacityExceeded))
        }

        fn remove_values(&mut self, _name: &'static FieldName) {
            self.removed = true;
        }
    }

    fn assert_sink_lines(sink: &TestSink, name: &'static FieldName, expected: &[&str], expected_sensitive: bool) {
        assert_eq!(sink.len(), 1, "unexpected extra header keys stored for {name}");
        let stored: Vec<_> = sink
            .lines(name)
            .expect("header must be stored under its canonical name")
            .repeated()
            .collect();
        let expected_bytes: Vec<&[u8]> = expected.iter().map(|value| value.as_bytes()).collect();
        let actual_bytes: Vec<&[u8]> = stored.iter().map(|value| value.as_bytes()).collect();
        assert_eq!(actual_bytes, expected_bytes, "stored wire bytes mismatch for {name}");
        for value in stored {
            assert_eq!(value.is_sensitive(), expected_sensitive, "stored sensitivity mismatch for {name}");
        }
    }

    fn expected_sensitivity(name: &'static FieldName, input_sensitive: bool) -> bool {
        match name {
            FieldName::Authorization | FieldName::Location | FieldName::SetCookie => true,
            FieldName::AccessControlAllowCredentials
            | FieldName::AccessControlMaxAge
            | FieldName::ContentLength
            | FieldName::SecWebSocketVersion => false,
            _ => input_sensitive,
        }
    }

    macro_rules! exercise_insert {
        ($header:ty, [$($value:literal),+ $(,)?]) => {{
            let expected: &[&str] = &[$($value),+];
            let name = <$header as Field>::name();
            for input_sensitive in [false, true] {
                let expected_sensitive = expected_sensitivity(name, input_sensitive);
                let values = [$(FieldValue::from_static($value).with_sensitive(input_sensitive)),+];
                let source = Source { name, values: &values };

                let mut owned_sink = TestSink::new();
                <$header as Field>::owned(&source)
                    .expect("fixture is valid")
                    .expect("fixture is present")
                    .insert_into(&mut owned_sink)
                    .expect("owned insertion succeeds");
                assert_sink_lines(&owned_sink, name, expected, expected_sensitive);

                let mut view_sink = TestSink::new();
                <$header as Field>::view(&source)
                    .expect("fixture is valid")
                    .expect("fixture is present")
                    .insert_into(&mut view_sink)
                    .expect("view insertion succeeds");
                assert_sink_lines(&view_sink, name, expected, expected_sensitive);
            }
            let values = [$(FieldValue::from_static($value)),+];
            let source = Source { name, values: &values };
            let mut sink = TestSink::new();
            <$header as Field>::owned(&source)
                .expect("fixture is valid")
                .expect("fixture is present")
                .insert_into(&mut sink)
                .expect("owned insertion succeeds");
            sink
        }};
    }

    macro_rules! exercise {
        ($header:ty, $setter:ident, [$($value:literal),+ $(,)?]) => {{
            let expected: &[&str] = &[$($value),+];
            let name = <$header as Field>::name();
            let _ = exercise_insert!($header, [$($value),+]);
            for input_sensitive in [false, true] {
                let expected_sensitive = expected_sensitivity(name, input_sensitive);
                let values = [$(FieldValue::from_static($value).with_sensitive(input_sensitive)),+];
                let source = Source { name, values: &values };
                let mut fluent_sink = TestSink::new();
                fluent_sink
                    .$setter(
                        <$header as Field>::owned(&source)
                            .expect("fixture is valid")
                            .expect("fixture is present"),
                    )
                    .expect("fluent insertion succeeds");
                assert_sink_lines(&fluent_sink, name, expected, expected_sensitive);
            }
        }};
    }

    #[test]
    #[cfg_attr(miri, ignore = "pure safe generated field-sink matrix is covered natively and under cargo careful")]
    fn every_generated_owned_view_and_fluent_path_inserts() {
        exercise!(Accept, set_accept, ["text/html"]);
        exercise!(AcceptEncoding, set_accept_encoding, ["gzip"]);
        exercise!(AcceptLanguage, set_accept_language, ["en-US"]);
        exercise!(Allow, set_allow, ["GET, POST"]);
        exercise!(Host, set_host, ["example.com:443"]);
        exercise!(Server, set_server, ["example/1.0"]);
        exercise!(Vary, set_vary, ["accept-encoding, origin"]);
        exercise!(AcceptRanges, set_accept_ranges, ["bytes"]);
        exercise!(ContentRange, set_content_range, ["bytes 0-1/2"]);
        exercise!(Range, set_range, ["bytes=0-1"]);
        exercise!(ETag, set_etag, ["\"a\""]);
        exercise!(Location, set_location, ["/docs"]);
        exercise!(UserAgent, set_user_agent, ["client/1"]);
        exercise!(ContentType, set_content_type, ["application/json"]);
        exercise!(IfMatch, set_if_match, ["\"a\""]);
        exercise!(IfNoneMatch, set_if_none_match, ["W/\"a\""]);
        exercise!(IfModifiedSince, set_if_modified_since, ["Sun, 06 Nov 1994 08:49:37 GMT"]);
        exercise!(IfUnmodifiedSince, set_if_unmodified_since, ["Sun, 06 Nov 1994 08:49:37 GMT"]);
        exercise!(IfRange, set_if_range, ["\"a\""]);
        exercise!(LastModified, set_last_modified, ["Sun, 06 Nov 1994 08:49:37 GMT"]);
        exercise!(AccessControlAllowCredentials, set_access_control_allow_credentials, ["true"]);
        exercise!(
            AccessControlAllowHeaders,
            set_access_control_allow_headers,
            ["content-type, x-request-id"]
        );
        exercise!(AccessControlAllowMethods, set_access_control_allow_methods, ["GET, POST"]);
        exercise!(AccessControlAllowOrigin, set_access_control_allow_origin, ["https://example.com"]);
        exercise!(
            AccessControlExposeHeaders,
            set_access_control_expose_headers,
            ["etag, x-request-id"]
        );
        exercise!(AccessControlMaxAge, set_access_control_max_age_value, ["600"]);
        exercise!(
            AccessControlRequestHeaders,
            set_access_control_request_headers,
            ["content-type, x-request-id"]
        );
        exercise!(AccessControlRequestMethod, set_access_control_request_method, ["POST"]);
        exercise!(ContentSecurityPolicy, set_content_security_policy, ["default-src 'self'"]);
        exercise!(ReferrerPolicy, set_referrer_policy, ["no-referrer"]);
        exercise!(
            StrictTransportSecurity,
            set_strict_transport_security,
            ["max-age=60; includeSubDomains"]
        );
        exercise!(XContentTypeOptions, set_x_content_type_options, ["nosniff"]);
        exercise!(SecWebSocketAccept, set_sec_websocket_accept, ["s3pPLMBiTxaQ9kYGzzhZRbK+xOo="]);
        exercise!(SecWebSocketExtensions, set_sec_websocket_extensions, ["permessage-deflate"]);
        exercise!(SecWebSocketKey, set_sec_websocket_key, ["dGhlIHNhbXBsZSBub25jZQ=="]);
        exercise!(SecWebSocketProtocol, set_sec_websocket_protocol, ["chat, superchat"]);
        exercise!(SecWebSocketVersion, set_sec_websocket_version, ["13"]);
        exercise!(Authorization<Basic>, set_basic_authorization, ["Basic Zm9vOmJhcg=="]);
        exercise!(Authorization<Bearer>, set_bearer_authorization, ["Bearer token"]);
        exercise!(SetCookie, set_set_cookie, ["a=1"]);
    }

    #[test]
    fn semantic_and_specialized_response_paths_insert() {
        let mut sink = exercise_insert!(CacheControl, ["private, max-age=60"]);
        sink.set_cache_control(
            CacheControl::public()
                .no_store()
                .must_revalidate()
                .immutable()
                .max_age(Duration::from_secs(u64::MAX))
                .extension_value("x-test", "enabled"),
        )
        .expect("cache plan inserts");
        assert_sink_lines(
            &sink,
            &FieldName::CacheControl,
            &["public, no-store, must-revalidate, immutable, max-age=18446744073709551615, x-test=enabled"],
            false,
        );

        sink.set_cache_control(CacheControl::private()).expect("private plan inserts");
        assert_sink_lines(&sink, &FieldName::CacheControl, &["private"], false);

        sink.set_cache_control(CacheControl::no_cache())
            .expect("no-cache plan inserts")
            .set_content_length(u64::MAX)
            .expect("content length inserts")
            .set_access_control_max_age(600)
            .expect("max age inserts")
            .set_access_control_max_age_duration(Duration::from_mins(5))
            .expect("duration inserts")
            .set_content_type(ContentType::json())
            .expect("JSON content type inserts");
        assert_eq!(
            sink.lines(&FieldName::CacheControl).unwrap().exactly_one().unwrap().as_bytes(),
            b"no-cache"
        );
        assert_eq!(
            sink.lines(&FieldName::ContentLength).unwrap().exactly_one().unwrap().as_bytes(),
            b"18446744073709551615"
        );
        assert_eq!(
            sink.lines(&FieldName::AccessControlMaxAge)
                .unwrap()
                .exactly_one()
                .unwrap()
                .as_bytes(),
            b"300"
        );
        assert_eq!(
            sink.lines(&FieldName::ContentType).unwrap().exactly_one().unwrap().as_bytes(),
            b"application/json"
        );

        let mut cookies = SetCookieOwned::new();
        cookies.push_str("a=1").expect("cookie is valid");
        sink.append_set_cookie(cookies).expect("first cookie append succeeds");
        let mut cookies = SetCookieOwned::new();
        cookies.push_str("b=2").expect("cookie is valid");
        sink.append_set_cookie(cookies).expect("second cookie append succeeds");
        let stored_cookies: Vec<_> = sink.lines(&FieldName::SetCookie).unwrap().repeated().collect();
        assert_eq!(
            stored_cookies.iter().map(|v| v.as_bytes()).collect::<Vec<_>>(),
            vec![b"a=1".as_slice(), b"b=2".as_slice()]
        );
        assert!(stored_cookies.iter().all(|v| v.is_sensitive()));

        ContentLengthOwned::new(42)
            .insert_into(&mut sink)
            .expect("numeric owned insertion succeeds");
        assert_eq!(
            sink.lines(&FieldName::ContentLength).unwrap().exactly_one().unwrap().as_bytes(),
            b"42"
        );
    }

    #[test]
    fn specialized_views_cover_wildcards_and_general_storage() {
        drop(exercise_insert!(IfMatch, ["*"]));
        drop(exercise_insert!(IfNoneMatch, ["*"]));
        drop(exercise_insert!(AcceptRanges, ["items"]));
        drop(exercise_insert!(SecWebSocketVersion, ["7, 8, 13"]));
        drop(exercise_insert!(ContentSecurityPolicy, ["default-src 'self'", "img-src https:"]));
        drop(exercise_insert!(ReferrerPolicy, ["no-referrer", "same-origin"]));
        drop(exercise_insert!(SecWebSocketExtensions, ["permessage-deflate", "x-test"]));
        drop(exercise_insert!(SecWebSocketProtocol, ["chat", "superchat"]));
        drop(exercise_insert!(SetCookie, ["a=1", "b=2"]));
    }

    #[test]
    fn borrowed_view_insertion_preserves_source_sensitivity() {
        let values = [FieldValue::from_static("client/1").with_sensitive(true)];
        let source = Source {
            name: &FieldName::UserAgent,
            values: &values,
        };
        let mut sink = TestSink::new();
        UserAgent::view(&source)
            .expect("fixture is valid")
            .expect("fixture is present")
            .insert_into(&mut sink)
            .expect("view insertion succeeds");
        assert!(
            sink.lines(&FieldName::UserAgent)
                .expect("inserted value")
                .exactly_one()
                .expect("one value")
                .is_sensitive()
        );

        let values = [
            FieldValue::from_static("text/html"),
            FieldValue::from_static("application/json").with_sensitive(true),
        ];
        let source = Source {
            name: &FieldName::Accept,
            values: &values,
        };
        Accept::view(&source)
            .expect("fixture is valid")
            .expect("fixture is present")
            .insert_into(&mut sink)
            .expect("view insertion succeeds");
        let inserted: Vec<_> = sink
            .lines(&FieldName::Accept)
            .expect("inserted values")
            .repeated()
            .map(FieldValueRef::is_sensitive)
            .collect();
        assert_eq!(inserted, [false, true]);
    }

    #[test]
    fn empty_cache_plan_reports_insertion_error() {
        let mut sink = TestSink::new();
        assert_eq!(
            sink.set_cache_control(CacheControlOwned::builder()).err(),
            Some(InsertError::new(InsertErrorKind::InvalidValue))
        );
    }

    #[test]
    fn fluent_methods_propagate_sink_failures() {
        let mut sink = RejectSink { removed: false };
        assert_eq!(
            sink.set_user_agent(UserAgentOwned::try_from_static("client/1").expect("valid"))
                .err(),
            Some(InsertError::new(InsertErrorKind::CapacityExceeded))
        );
        assert_eq!(
            sink.set_content_length(42).err(),
            Some(InsertError::new(InsertErrorKind::CapacityExceeded))
        );
        assert_eq!(
            sink.set_access_control_max_age(600).err(),
            Some(InsertError::new(InsertErrorKind::CapacityExceeded))
        );

        let mut cookies = SetCookieOwned::new();
        cookies.push_str("a=1").expect("valid cookie");
        assert_eq!(
            sink.append_set_cookie(cookies).err(),
            Some(InsertError::new(InsertErrorKind::CapacityExceeded))
        );

        sink.remove_values(&FieldName::UserAgent);
        assert!(sink.removed);
    }
}
