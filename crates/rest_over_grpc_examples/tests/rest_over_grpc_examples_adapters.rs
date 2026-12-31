// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Header propagation, media types and read errors in the example adapters.

use std::io;
use std::task::Poll;

use bytes::Bytes;
use futures::executor::block_on;
use futures_util::stream;
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE, ETAG, LOCATION};
use http::{Request, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt as _, Empty, Full, StreamBody};
use rest_over_grpc::serving::DEFAULT_MAX_BODY_BYTES;
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

#[path = "../examples/serving/custom_body.rs"]
mod custom_body;
#[path = "../examples/handling/upload.rs"]
mod upload;

use custom_body::handle;
use upload::route;

#[test]
fn unary_routes_preserve_handler_headers() {
    let library = Transcoder::new(InMemoryLibrary);
    let read = Request::get("/v1/shelves/history").body(Empty::<Bytes>::new()).unwrap();
    let response = block_on(route(&library, read));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[ETAG], "\"shelf-v1\"");

    let create = Request::post("/v1/shelves")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from_static(br#"{"theme":"mystery"}"#)))
        .unwrap();
    let response = block_on(route(&library, create));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[LOCATION], "/v1/shelves/created");
}

#[test]
fn unary_body_read_failure_returns_bad_request() {
    let library = Transcoder::new(InMemoryLibrary);
    let body = StreamBody::new(stream::iter([Err::<Frame<Bytes>, _>(io::Error::other("body read failed"))]));
    let request = Request::post("/v1/shelves").body(body).unwrap();
    let response = block_on(route(&library, request));
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = block_on(response.into_body().collect()).unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["message"],
        "failed to read the request body"
    );
}

#[test]
fn unary_body_limit_rejects_before_reading_the_next_frame() {
    let library = Transcoder::new(InMemoryLibrary);
    let mut frames = [
        Ok(Frame::data(Bytes::from(vec![0; DEFAULT_MAX_BODY_BYTES]))),
        Ok(Frame::data(Bytes::from_static(b"x"))),
        Err(io::Error::other("read past limit")),
    ]
    .into_iter();
    let mut polls = 0;
    let body = StreamBody::new(stream::poll_fn(|_| {
        polls += 1;
        Poll::Ready(frames.next())
    }));
    let request = Request::post("/unregistered").body(body).unwrap();
    assert_eq!(block_on(route(&library, request)).status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(polls, 2);
}

#[test]
fn read_preserves_etag_alongside_cors_header() {
    let library = Transcoder::new(InMemoryLibrary);
    let request = Request::get("/v1/shelves/history").body(Full::new(Bytes::new())).unwrap();
    let response = block_on(handle(&library, request));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[ETAG], "\"shelf-v1\"");
    assert_eq!(response.headers()[ACCESS_CONTROL_ALLOW_ORIGIN], "*");
}

#[test]
fn create_accepts_only_json() {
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
        let response = block_on(handle(&library, request));
        assert_eq!(response.status(), expected, "{content_type:?}");
    }
}

#[test]
fn create_preserves_location_alongside_cors_header() {
    let library = Transcoder::new(InMemoryLibrary);
    let request = Request::post("/v1/shelves")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from_static(br#"{"theme":"mystery"}"#)))
        .unwrap();
    let response = block_on(handle(&library, request));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[LOCATION], "/v1/shelves/created");
    assert_eq!(response.headers()[ACCESS_CONTROL_ALLOW_ORIGIN], "*");
}
