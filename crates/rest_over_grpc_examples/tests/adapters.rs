// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exercise the HTTP adapters used by the runnable examples.

use std::io;

use bytes::Bytes;
use futures::executor::block_on;
use futures_util::stream;
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE, ETAG, LOCATION};
use http::{Request, StatusCode};
use http_body::Frame;
use http_body_util::{Empty, Full, StreamBody};
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

#[path = "../examples/handling/client_streaming_upload.rs"]
#[expect(dead_code, reason = "the example's main and report functions are not test entry points")]
mod client_streaming_upload;
#[path = "../examples/serving/custom_body_handling.rs"]
#[expect(dead_code, reason = "the example's main function is not a test entry point")]
mod custom_body_handling;

#[test]
fn unary_routes_preserve_handler_headers() {
    let library = Transcoder::new(InMemoryLibrary);
    let read = Request::get("/v1/shelves/history").body(Empty::<Bytes>::new()).unwrap();
    let response = block_on(client_streaming_upload::route(&library, read));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[ETAG], "\"shelf-v1\"");

    let create = Request::post("/v1/shelves")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from_static(br#"{"theme":"mystery"}"#)))
        .unwrap();
    let response = block_on(client_streaming_upload::route(&library, create));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[LOCATION], "/v1/shelves/created");
}

#[test]
fn unary_body_read_failure_returns_bad_request() {
    let library = Transcoder::new(InMemoryLibrary);
    let body = StreamBody::new(stream::iter([Err::<Frame<Bytes>, _>(io::Error::other("body read failed"))]));
    let request = Request::post("/v1/shelves").body(body).unwrap();
    let response = block_on(client_streaming_upload::route(&library, request));
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.body(), b"error reading request body");
}

#[test]
fn read_preserves_etag_alongside_cors_header() {
    let library = Transcoder::new(InMemoryLibrary);
    let request = Request::get("/v1/shelves/history").body(Full::new(Bytes::new())).unwrap();
    let response = block_on(custom_body_handling::handle(&library, request));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[ETAG], "\"shelf-v1\"");
    assert_eq!(response.headers()[ACCESS_CONTROL_ALLOW_ORIGIN], "*");
}

#[test]
fn create_accepts_only_json_and_preserves_location() {
    let library = Transcoder::new(InMemoryLibrary);
    for (content_type, expected) in [
        (Some("application/json; charset=utf-8"), StatusCode::OK),
        (Some("Application/JSON"), StatusCode::OK),
        (None, StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (Some("application/jsonp"), StatusCode::UNSUPPORTED_MEDIA_TYPE),
    ] {
        let mut request = Request::post("/v1/shelves");
        if let Some(value) = content_type {
            request = request.header(CONTENT_TYPE, value);
        }
        let request = request.body(Full::new(Bytes::from_static(br#"{"theme":"mystery"}"#))).unwrap();
        let response = block_on(custom_body_handling::handle(&library, request));
        assert_eq!(response.status(), expected, "{content_type:?}");
        if expected == StatusCode::OK {
            assert_eq!(response.headers()[LOCATION], "/v1/shelves/created");
            assert_eq!(response.headers()[ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        }
    }
}
