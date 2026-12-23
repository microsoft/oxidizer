// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! End-to-end tests of the `http`/`tower` adapter driving the generated
//! transcoder, as a real server would.

use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use futures::executor::block_on;
use futures::stream;
use http::{Method, Request, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt as _, Full, StreamBody};
use rest_over_grpc::serving::{DEFAULT_MAX_BODY_BYTES, RestBody, RestService, serve_http, serve_http_fn};
use rest_over_grpc::transcoding::HttpResponse;
use rest_over_grpc_tests::custom::{InMemoryLibrary, Transcoder};
use serde_json::Value;
use tower_service::Service as _;

/// Parses an adapter response body ([`RestBody`], an [`http_body::Body`]) as
/// JSON, collecting it before parsing.
async fn body_json(response: http::Response<RestBody>) -> Value {
    let bytes = response.into_body().collect().await.expect("body collects").to_bytes();
    serde_json::from_slice(&bytes).expect("json")
}

#[test]
fn single_frame_dispatches_the_complete_body_up_to_the_limit() {
    for len in [0, 1024, DEFAULT_MAX_BODY_BYTES, DEFAULT_MAX_BODY_BYTES + 1] {
        let payload = Bytes::from(vec![b'x'; len]);
        let mut received = None;
        let response = block_on(serve_http_fn(Request::new(Full::new(payload.clone())), |_, _, _, body| {
            received = Some(body);
            std::future::ready(HttpResponse::ok_json(Vec::new()))
        }));
        if len <= DEFAULT_MAX_BODY_BYTES {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(received, Some(payload));
        } else {
            assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
            assert!(received.is_none());
        }
    }
}

#[test]
fn rejects_body_over_limit_across_frames_before_dispatch() {
    let frames = [Bytes::from(vec![0; DEFAULT_MAX_BODY_BYTES]), Bytes::from_static(b"x")];
    let body = StreamBody::new(stream::iter(frames.map(|data| Ok::<_, Infallible>(Frame::data(data)))));
    let mut called = false;
    let response = block_on(serve_http_fn(Request::new(body), |_, _, _, _| {
        called = true;
        std::future::ready(HttpResponse::ok_json(Vec::new()))
    }));
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!called);
}

#[cfg_attr(miri, ignore = "Tokio runtime unsupported under Miri; native tests cover generated serving")]
#[tokio::test]
async fn serve_http_end_to_end() {
    let request = Request::builder()
        .method(Method::GET)
        .uri("/v1/shelves/history")
        .body(Full::new(Bytes::new()))
        .expect("valid request");

    let response = serve_http(request, &Transcoder::new(InMemoryLibrary)).await;
    assert_eq!(response.status().as_u16(), 200);
    let json = body_json(response).await;
    assert_eq!(json["name"], "shelves/history");
}

#[cfg_attr(miri, ignore = "Tokio runtime unsupported under Miri; native tests cover generated serving")]
#[tokio::test]
async fn tower_service_with_query_and_body() {
    let mut service = RestService::new(Arc::new(Transcoder::new(InMemoryLibrary)));

    let list = Request::builder()
        .method(Method::GET)
        .uri("/v1/shelves?filter=science")
        .body(Full::new(Bytes::new()))
        .expect("valid request");
    let response = service.call(list).await.expect("infallible");
    assert_eq!(response.status().as_u16(), 200);
    let json = body_json(response).await;
    assert_eq!(json["shelves"].as_array().expect("array").len(), 1);

    let create = Request::builder()
        .method(Method::POST)
        .uri("/v1/shelves")
        .body(Full::new(Bytes::from_static(br#"{"theme":"poetry"}"#)))
        .expect("valid request");
    let response = service.call(create).await.expect("infallible");
    assert_eq!(response.status().as_u16(), 200);
    let json = body_json(response).await;
    assert_eq!(json["theme"], "poetry");
}

#[cfg_attr(miri, ignore = "Tokio runtime unsupported under Miri; native tests cover generated serving")]
#[tokio::test]
async fn adapter_reports_not_found() {
    let mut service = RestService::new(Arc::new(Transcoder::new(InMemoryLibrary)));
    let request = Request::builder()
        .method(Method::GET)
        .uri("/v1/widgets/1")
        .body(Full::new(Bytes::new()))
        .expect("valid request");
    let response = service.call(request).await.expect("infallible");
    assert_eq!(response.status().as_u16(), 404);
}
