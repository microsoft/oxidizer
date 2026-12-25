// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Regression coverage for upload routing.

use std::io;

use bytes::Bytes;
use futures_util::stream;
use http::{Method, Request, StatusCode};
use http_body::Frame;
use http_body_util::StreamBody;
use rest_over_grpc_examples::client_streaming_upload::route;
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

#[test]
fn unary_body_read_failure_returns_bad_request() {
    let library = Transcoder::new(InMemoryLibrary);
    let body = StreamBody::new(stream::iter([Err::<Frame<Bytes>, _>(io::Error::other("body read failed"))]));
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/shelves")
        .body(body)
        .expect("request builds");

    let response = futures::executor::block_on(route(&library, request));

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.body(), b"error reading request body");
}
