// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The scheme that the events of a server request record as `url.scheme`.

use http::{HeaderName, Request};
use http_extensions::ConnectionScheme;
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{DecodeError, FieldName};

use crate::shared::OTHER;

/// The header in which a gateway passes on the scheme of the original client request, if it does not use `Forwarded`.
const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

/// The name of the `proto` parameter of `Forwarded`, with the `=` that ends it.
const PROTO: &[u8] = b"proto=";

/// The value of `url.scheme` for `request`, from the first of these sources that gives a scheme, or `None` if none
/// gives one:
///
/// 1. The first `proto` of the `Forwarded` header, else the first value of `X-Forwarded-Proto`, which a gateway passes
///    on. OpenTelemetry asks for the scheme of the original client request before the scheme of the request that the
///    server received.
/// 2. The scheme of the request URI, which an absolute-form request target or the HTTP/2 `:scheme` gives. RFC 9112,
///    section 3.3, takes the scheme of an absolute-form target before the scheme that the server knows.
/// 3. The [`ConnectionScheme`] that the server put into the request extensions.
///
/// `http` and `https`, in any letter case, keep their names, and any other scheme becomes `_OTHER`. The client can
/// choose the headers and the URI, so recording other schemes as they are would let a client add metric series.
pub(crate) fn url_scheme<B>(request: &Request<B>) -> Option<&'static str> {
    forwarded_proto(request)
        .or_else(|| x_forwarded_proto(request))
        .or_else(|| request.uri().scheme_str().map(str::as_bytes))
        .map(scheme_name)
        .or_else(|| {
            request.extensions().get::<ConnectionScheme>().map(|scheme| match scheme {
                ConnectionScheme::Http => "http",
                ConnectionScheme::Https => "https",
            })
        })
}

/// The value of `url.scheme` for `scheme`.
fn scheme_name(scheme: &[u8]) -> &'static str {
    if scheme.eq_ignore_ascii_case(b"http") {
        "http"
    } else if scheme.eq_ignore_ascii_case(b"https") {
        "https"
    } else {
        OTHER
    }
}

/// The first `proto` with a value in the elements of the `Forwarded` header of `request`, without its quotes, or
/// `None` if the header has no such `proto` or cannot be read up to it.
fn forwarded_proto<B>(request: &Request<B>) -> Option<&[u8]> {
    let lines = request.headers().lines(&FieldName::Forwarded)?;
    // A header that cannot be read passes on no scheme, so the next source applies.
    first_proto(&lines).ok().flatten()
}

/// The first `proto` with a value in the elements of `lines`, without its quotes.
fn first_proto<'a>(lines: &FieldLines<'a>) -> Result<Option<&'a [u8]>, DecodeError> {
    for element in lines.comma_items() {
        for pair in FieldLines::single(&FieldName::Forwarded, element?).semicolon_items() {
            if let Some(proto) = proto_value(pair?) {
                return Ok(Some(proto));
            }
        }
    }
    Ok(None)
}

/// The value of the parameter `pair` without its quotes, if the name of the parameter is `proto` and the value is not
/// empty.
fn proto_value(pair: &[u8]) -> Option<&[u8]> {
    let (name, value) = pair.split_at_checked(PROTO.len())?;
    if !name.eq_ignore_ascii_case(PROTO) {
        return None;
    }
    let value = value
        .strip_prefix(b"\"")
        .and_then(|value| value.strip_suffix(b"\""))
        .unwrap_or(value);
    (!value.is_empty()).then_some(value)
}

/// The first value of the `X-Forwarded-Proto` header of `request`.
fn x_forwarded_proto<B>(request: &Request<B>) -> Option<&[u8]> {
    request
        .headers()
        .get_all(X_FORWARDED_PROTO)
        .iter()
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b','))
        .map(<[u8]>::trim_ascii)
        // RFC 9110 section 5.6.1.2 requires recipients to ignore empty members that result from combined headers.
        .find(|proto| !proto.is_empty())
}
