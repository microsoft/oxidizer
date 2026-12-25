// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Handling a client-streaming gRPC API (e.g. a chunked upload) alongside
//! `rest_over_grpc`.
//!
//! Client-streaming and bidirectional RPCs have no `google.api.http` mapping — an
//! HTTP request is a single message — so `rest_over_grpc::build` rejects them at
//! codegen time (*"method X is streaming, which cannot be transcoded to unary
//! REST"*). And even reframed as unary, the transcoder buffers the whole request
//! body as one JSON `&[u8]`, so it is unsuitable for large or binary uploads.
//!
//! The fix is to *not* transcode the upload: give it a dedicated HTTP handler
//! that reads the body incrementally and forwards each chunk to your native gRPC
//! client-streaming call (or straight to blob storage), and let `rest_over_grpc`
//! handle the surrounding JSON routes. This example shows that composition: a
//! tiny router sends `/v1/...` JSON routes through the size-limited `serve_http` adapter, and
//! a `POST /v1/videos:upload` route through a streaming handler that reads the
//! body one frame at a time and never touches `transcode`.
//!
//! Run with:
//!
//! ```text
//! cargo run -p rest_over_grpc_examples --example client_streaming_upload
//! ```

use std::convert::Infallible;

use bytes::Bytes;
use http::{Method, Request, Response};
use http_body::Frame;
use http_body_util::{BodyExt as _, Empty, StreamBody};
use rest_over_grpc::serving::RestBody;
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

mod upload;
use upload::route;

async fn report(label: &str, response: Response<RestBody>) {
    let (parts, body) = response.into_parts();
    let bytes = body
        .collect()
        .await
        .expect("both example routes return buffered responses")
        .to_bytes();
    println!("{label} -> {} {}", parts.status, String::from_utf8_lossy(&bytes));
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let library = Transcoder::new(InMemoryLibrary);

    let get = Request::builder()
        .method(Method::GET)
        .uri("/v1/shelves/history")
        .body(Empty::<Bytes>::new())
        .expect("request builds");
    report("GET /v1/shelves/history", route(&library, get).await).await;

    let chunks = [b"chunk-0-data".as_slice(), b"chunk-1-data", b"chunk-2-data"]
        .into_iter()
        .map(|bytes| Ok::<_, Infallible>(Frame::data(Bytes::from_static(bytes))));
    let upload = Request::builder()
        .method(Method::POST)
        .uri("/v1/videos:upload")
        .body(StreamBody::new(futures_util::stream::iter(chunks)))
        .expect("request builds");
    report("POST /v1/videos:upload", route(&library, upload).await).await;
}
