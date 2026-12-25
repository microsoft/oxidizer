// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Routes binary uploads around JSON transcoding.
//!
//! Client-streaming gRPC methods do not have `google.api.http` mappings. This
//! module demonstrates a dedicated HTTP upload route that reads each body frame
//! as it arrives while forwarding the remaining routes to the generated
//! [`crate::custom::Transcoder`].

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Method, Request, Response, StatusCode};
use http_body::Body;
use http_body_util::BodyExt as _;
use rest_over_grpc::transcoding::{Transcode, TranscodeResponse};

use crate::custom::{InMemoryLibrary, Transcoder};

// The example cap is deliberately small enough to make the limit visible
// without permitting an unbounded upload.
const MAX_UPLOAD: usize = 8 * 1024 * 1024;

/// Records the upload progress returned to the demonstration client.
#[derive(Default)]
struct UploadSummary {
    /// Number of data frames received from the request body.
    chunks: usize,
    /// Number of bytes received across all data frames.
    bytes: usize,
}

/// Routes an upload request or sends another request through the transcoder.
///
/// Only `POST /v1/videos:upload` reads the request body one frame at a time.
/// The upload route rejects bodies larger than 8 MiB with HTTP 413.
///
/// For all other routes, the router buffers the request body before passing it
/// to the transcoder. Those routes must produce unary gRPC responses because
/// this demo returns a fully buffered response; it rejects streaming responses
/// with HTTP 500.
pub async fn route<B>(library: &Transcoder<InMemoryLibrary>, request: Request<B>) -> Response<Vec<u8>>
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
    json(response.status(), response.into_body())
}

/// Reads an upload body without buffering the complete request.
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
            continue;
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

/// Builds a JSON response for the upload router.
fn json(status: StatusCode, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .expect("all response builder inputs are fixed valid values")
}

/// Builds a plain-text response for the upload router.
fn text(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain")
        .body(message.as_bytes().to_vec())
        .expect("all response builder inputs are fixed valid values")
}
