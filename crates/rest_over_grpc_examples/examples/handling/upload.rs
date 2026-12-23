// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Routes uploads separately from transcoded unary requests.

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Method, Request, Response, StatusCode};
use http_body::Body;
use http_body_util::BodyExt as _;
use rest_over_grpc::transcoding::{Transcode, TranscodeResponse};
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

/// A deliberately small cap; the point is that a streaming handler can enforce a
/// limit *before* buffering the whole body, which the transcoder cannot.
const MAX_UPLOAD: usize = 8 * 1024 * 1024;

/// Stand-in for the result of a native gRPC client-streaming handler. A real one
/// would consume a stream of decoded request messages (e.g.
/// `tonic::Streaming<VideoChunk>`) and return a single response; here it just
/// tallies what it received.
#[derive(Default)]
struct UploadSummary {
    chunks: usize,
    bytes: usize,
}

/// Reads an HTTP body one frame at a time, forwarding each chunk onward and never
/// holding more than a single chunk in memory. This is what replaces the
/// (impossible) transcoded client-streaming RPC.
async fn handle_upload<B>(request: Request<B>) -> Response<Vec<u8>>
where
    B: Body<Data = Bytes> + Unpin,
{
    let mut body = request.into_body();
    let mut summary = UploadSummary::default();

    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return text(StatusCode::BAD_REQUEST, "error reading upload body");
        };
        let Ok(chunk) = frame.into_data() else {
            continue; // a trailers frame, not data
        };

        summary.bytes += chunk.len();
        if summary.bytes > MAX_UPLOAD {
            return text(StatusCode::PAYLOAD_TOO_LARGE, "upload too large");
        }
        summary.chunks += 1;
    }

    json(
        StatusCode::OK,
        format!(r#"{{"chunks":{},"bytes":{}}}"#, summary.chunks, summary.bytes).into_bytes(),
    )
}

/// The outer router: the upload route goes through the streaming handler; every
/// other route is transcoded through the generated `transcode`.
pub(super) async fn route<B>(library: &Transcoder<InMemoryLibrary>, request: Request<B>) -> Response<Vec<u8>>
where
    B: Body<Data = Bytes> + Unpin,
{
    if request.method() == Method::POST && request.uri().path() == "/v1/videos:upload" {
        return handle_upload(request).await;
    }

    let method = request.method().clone();
    let target = request.uri().path_and_query().map_or("/", |pq| pq.as_str()).to_owned();
    let headers = request.headers().clone();
    let bytes = match request.into_body().collect().await {
        Ok(body) => body.to_bytes(),
        Err(_) => return text(StatusCode::BAD_REQUEST, "error reading request body"),
    };
    let TranscodeResponse::Unary(response) = library.transcode(method.as_str(), &target, headers, &bytes).await else {
        return text(StatusCode::INTERNAL_SERVER_ERROR, "unexpected streaming response");
    };
    response.into_http()
}

fn json(status: StatusCode, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .expect("response builds")
}

fn text(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain")
        .body(message.as_bytes().to_vec())
        .expect("response builds")
}
