// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for server-streaming responses through the HTTP
//! adapter (`serve_http_fn`, `serve_http`, and `RestService`), which forward
//! streaming frames to the wire incrementally while still buffering unary
//! responses.

#![cfg(feature = "tower")]

use futures::executor::block_on;
use futures_util::stream;
use http_body_util::{BodyExt as _, Full};
use rest_over_grpc::handling::Status;
use rest_over_grpc::serving::{RestService, serve_http_fn};
use rest_over_grpc::transcoding::{HttpResponse, StreamEncoding, StreamingResponse, TranscodeResponse};
use serde::Serialize;
use tower_service::Service as _;

#[derive(Serialize)]
struct Tick {
    n: u32,
}

fn request(accept: &str) -> http::Request<Full<bytes::Bytes>> {
    http::Request::builder()
        .method("GET")
        .uri("/x")
        .header(http::header::ACCEPT, accept)
        .body(Full::new(bytes::Bytes::new()))
        .expect("valid request")
}

/// A hand-written [`Transcode`](rest_over_grpc::transcoding::Transcode) that
/// always answers with a server-streaming response, used to exercise the
/// streaming path of the service.
#[derive(Clone)]
struct TickStream;

impl rest_over_grpc::transcoding::Transcode for TickStream {
    fn try_transcode(
        &self,
        _method: &str,
        _target: &str,
        _headers: http::HeaderMap,
        _body: &[u8],
    ) -> impl core::future::Future<Output = Option<TranscodeResponse>> + Send {
        let items = stream::iter(vec![Ok::<_, Status>(Tick { n: 9 })]);
        async move {
            Some(TranscodeResponse::Streaming(StreamingResponse::encode(
                items,
                StreamEncoding::JsonArray,
            )))
        }
    }
}

#[test]
fn serve_http_fn_streams_ndjson_frames() {
    block_on(async {
        let response = serve_http_fn(request("application/x-ndjson"), |_method, _uri, _headers, _body| async {
            let items = stream::iter(vec![Ok::<_, Status>(Tick { n: 1 }), Ok(Tick { n: 2 })]);
            TranscodeResponse::Streaming(StreamingResponse::encode(items, StreamEncoding::NdJson))
        })
        .await;

        assert_eq!(response.status(), http::StatusCode::OK);
        assert_eq!(response.headers()[http::header::CONTENT_TYPE], "application/x-ndjson");
        let body = response.into_body().collect().await.expect("body collects").to_bytes();
        assert_eq!(body.as_ref(), b"{\"n\":1}\n{\"n\":2}\n");
    });
}

#[test]
fn serve_http_fn_applies_response_headers_and_content_type() {
    block_on(async {
        let response = serve_http_fn(request("application/json"), |_method, _uri, _headers, _body| async {
            let mut streaming = StreamingResponse::encode(stream::iter(vec![Ok::<_, Status>(Tick { n: 7 })]), StreamEncoding::JsonArray);
            let mut headers = http::HeaderMap::new();
            _ = headers.insert("x-trace", "abc".parse().expect("valid header value"));
            streaming.merge_headers(headers);
            TranscodeResponse::Streaming(streaming)
        })
        .await;

        assert_eq!(response.headers()["x-trace"], "abc");
        assert_eq!(response.headers()[http::header::CONTENT_TYPE], "application/json");
        let body = response.into_body().collect().await.expect("body collects").to_bytes();
        assert_eq!(body.as_ref(), b"[{\"n\":7}]");
    });
}

#[test]
fn serve_http_fn_buffers_unary_responses() {
    block_on(async {
        let response = serve_http_fn(request("*/*"), |_method, _uri, _headers, _body| async {
            TranscodeResponse::Unary(HttpResponse::ok_json(br#"{"ok":true}"#.to_vec()))
        })
        .await;

        assert_eq!(response.status(), http::StatusCode::OK);
        assert_eq!(response.headers()[http::header::CONTENT_TYPE], "application/json");
        let body = response.into_body().collect().await.expect("body collects").to_bytes();
        assert_eq!(body.as_ref(), br#"{"ok":true}"#);
    });
}

#[test]
fn serve_http_fn_terminates_body_on_mid_stream_error() {
    block_on(async {
        let response = serve_http_fn(request("application/x-ndjson"), |_method, _uri, _headers, _body| async {
            let items = stream::iter(vec![Ok::<_, Status>(Tick { n: 1 }), Err(Status::internal("boom"))]);
            TranscodeResponse::Streaming(StreamingResponse::encode(items, StreamEncoding::NdJson))
        })
        .await;

        // The committed status cannot reflect a later stream error.
        assert_eq!(response.status(), http::StatusCode::OK);
        let collected = response.into_body().collect().await;
        assert!(collected.is_err(), "a mid-stream error terminates the body");
    });
}

#[test]
fn rest_service_serves_frames() {
    block_on(async {
        let mut service = RestService::new(TickStream);

        let response = service.call(request("application/json")).await.expect("infallible");
        let body = response.into_body().collect().await.expect("body collects").to_bytes();
        assert_eq!(body.as_ref(), b"[{\"n\":9}]");
    });
}

#[cfg(feature = "layered")]
#[test]
fn rest_service_serves_frames_via_layered() {
    block_on(async {
        use layered::Service as _;

        let service = RestService::new(TickStream);

        let response = service.execute(request("application/json")).await;
        let body = response.into_body().collect().await.expect("body collects").to_bytes();
        assert_eq!(body.as_ref(), b"[{\"n\":9}]");
    });
}

#[test]
fn serve_http_wires_a_streaming_transcode_impl() {
    block_on(async {
        use rest_over_grpc::serving::serve_http;

        let response = serve_http(request("application/json"), &TickStream).await;
        let body = response.into_body().collect().await.expect("body collects").to_bytes();
        assert_eq!(body.as_ref(), b"[{\"n\":9}]");
    });
}
