// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Applies the example's body policy and preserves unary response headers.

use bytes::Bytes;
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE};
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use rest_over_grpc::transcoding::{Transcode, TranscodeResponse};
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

/// A deliberately small cap so the example can show a `413` without a huge body.
pub(super) const MAX_BODY: usize = 1024;

/// Marker for a body that exceeds [`MAX_BODY`].
struct TooLarge;

pub(super) async fn handle(library: &Transcoder<InMemoryLibrary>, request: Request<Full<Bytes>>) -> Response<Vec<u8>> {
    let (parts, body) = request.into_parts();

    let expects_body = matches!(parts.method, Method::POST | Method::PUT | Method::PATCH);
    if expects_body && !is_json(parts.headers.get(CONTENT_TYPE)) {
        return json(StatusCode::UNSUPPORTED_MEDIA_TYPE, br#"{"error":"expected application/json"}"#);
    }

    let bytes = match read_capped(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(TooLarge) => return json(StatusCode::PAYLOAD_TOO_LARGE, br#"{"error":"payload too large"}"#),
    };

    let target = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
    let TranscodeResponse::Unary(response) = library.transcode(parts.method.as_str(), target, parts.headers, &bytes).await else {
        return json(StatusCode::INTERNAL_SERVER_ERROR, br#"{"error":"unexpected streaming response"}"#);
    };

    let mut response = response.into_http();
    response
        .headers_mut()
        .insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    response
}

/// Collects a body, failing if it exceeds `max`.
///
/// A real server reading a streaming body would track the running total and bail
/// as soon as it crosses `max`; a [`Full`] body is already in memory, so here we
/// simply check the collected length.
async fn read_capped(body: Full<Bytes>, max: usize) -> Result<Bytes, TooLarge> {
    let bytes = body
        .collect()
        .await
        .expect("Full<Bytes> cannot fail because its body error type is Infallible")
        .to_bytes();
    if bytes.len() > max { Err(TooLarge) } else { Ok(bytes) }
}

fn is_json(value: Option<&HeaderValue>) -> bool {
    value.and_then(|value| value.to_str().ok()).is_some_and(|value| {
        let media_type = value.split_once(';').map_or(value, |(media_type, _)| media_type);
        media_type.trim().eq_ignore_ascii_case("application/json")
    })
}

fn json(status: StatusCode, body: &[u8]) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_vec())
        .expect("response builds")
}
