// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared CORS tokens convert to HTTP names and methods.

use http_headers::headers::{
    AccessControlAllowHeadersOwned, AccessControlAllowMethodsOwned, AccessControlExposeHeadersOwned, AccessControlRequestHeadersOwned,
    AccessControlRequestMethodOwned,
};

#[test]
fn shared_cors_tokens_convert_to_http_names_and_methods() {
    let allowed = AccessControlAllowHeadersOwned::from_header_names(["Content-Type", "X-Trace"]).unwrap();
    let exposed = AccessControlExposeHeadersOwned::from_header_names(["Content-Type", "X-Trace"]).unwrap();
    let requested = AccessControlRequestHeadersOwned::from_header_names(["Content-Type", "X-Trace"]).unwrap();
    for names in [
        allowed.header_names().collect::<Vec<_>>(),
        exposed.header_names().collect(),
        requested.header_names().collect(),
    ] {
        assert_eq!(names[0].try_to_http_header_name().unwrap(), http::header::CONTENT_TYPE);
        assert_eq!(names[1].try_to_http_header_name().unwrap().as_str(), "x-trace");
        assert_eq!(names[1].as_str(), "X-Trace");
    }
    let allowed = AccessControlAllowMethodsOwned::from_methods(["GET", "get", "X-CUSTOM", "*"]).unwrap();
    for method in &allowed {
        assert_eq!(method.try_to_method().unwrap().as_str(), method.as_str());
        let requested = AccessControlRequestMethodOwned::from_method(method.as_str()).unwrap();
        assert_eq!(
            requested.method().unwrap().try_to_method().unwrap(),
            method.try_to_method().unwrap()
        );
    }
}
