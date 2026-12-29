// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP adapter coverage for public API conformance guarantees.

use http_headers::headers::*;
use http_headers::source::{FieldLines, FieldSource};
use http_headers::{FieldName, FieldValue};

struct OneLineSource {
    name: &'static FieldName,
    value: FieldValue,
}

impl FieldSource for OneLineSource {
    fn lines(&self, name: &'static FieldName) -> Option<FieldLines<'_>> {
        (self.name == name).then(|| FieldLines::single(name, self.value.as_bytes()))
    }
}

macro_rules! assert_http_inherent_operations {
    ($(($header:ty, $sample:literal)),+ $(,)?) => {
        $(
            let name = <$header as http_headers::Field>::name();
            let source = OneLineSource {
                name,
                value: FieldValue::from_static($sample),
            };
            let owned = <$header>::owned(&source).unwrap().unwrap();
            let sample: &str = $sample;

            let mut header_map = http::HeaderMap::new();
            <$header>::insert(&mut header_map, owned).unwrap();
            let stored: Vec<_> = header_map.lines(name).unwrap().repeated().collect();
            assert_eq!(stored.len(), 1, "expected 1 line in HeaderMap for {name}");
            assert_eq!(stored[0].as_bytes(), sample.as_bytes(), "HeaderMap wire mismatch for {name}");
            assert!(<$header>::view(&header_map).unwrap().is_some());
            <$header>::remove(&mut header_map);
            assert!(header_map.lines(name).is_none(), "HeaderMap remove failed for {name}");
        )+
    };
}

#[test]
fn all_42_built_in_instantiations_support_http_header_map_operations() {
    assert_http_inherent_operations!(
        (CacheControl, "private, max-age=60"),
        (Accept, "text/html"),
        (AcceptEncoding, "gzip"),
        (AcceptLanguage, "en-US"),
        (Allow, "GET, POST"),
        (Host, "example.com:443"),
        (Server, "example/1.0"),
        (Vary, "accept-encoding, origin"),
        (AcceptRanges, "bytes"),
        (ContentRange, "bytes 0-1/2"),
        (Range, "bytes=0-1"),
        (ETag, "\"a\""),
        (Location, "/docs"),
        (UserAgent, "client/1"),
        (ContentType, "application/json"),
        (IfMatch, "\"a\""),
        (IfNoneMatch, "W/\"a\""),
        (IfModifiedSince, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (IfUnmodifiedSince, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (IfRange, "\"a\""),
        (LastModified, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (AccessControlAllowCredentials, "true"),
        (AccessControlAllowHeaders, "content-type, x-request-id"),
        (AccessControlAllowMethods, "GET, POST"),
        (AccessControlAllowOrigin, "https://example.com"),
        (AccessControlExposeHeaders, "etag, x-request-id"),
        (AccessControlMaxAge, "600"),
        (AccessControlRequestHeaders, "content-type, x-request-id"),
        (AccessControlRequestMethod, "POST"),
        (ContentSecurityPolicy, "default-src 'self'"),
        (ReferrerPolicy, "no-referrer"),
        (StrictTransportSecurity, "max-age=60; includeSubDomains"),
        (XContentTypeOptions, "nosniff"),
        (SecWebSocketAccept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        (SecWebSocketExtensions, "permessage-deflate"),
        (SecWebSocketKey, "dGhlIHNhbXBsZSBub25jZQ=="),
        (SecWebSocketProtocol, "chat, superchat"),
        (SecWebSocketVersion, "13"),
        (Authorization<Basic>, "Basic Zm9vOmJhcg=="),
        (Authorization<Bearer>, "Bearer token"),
        (SetCookie, "a=1"),
        (ContentLength, "42"),
    );
}
