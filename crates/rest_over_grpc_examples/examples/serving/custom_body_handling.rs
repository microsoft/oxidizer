// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Custom request-body handling by calling the generated `transcode` directly.
//!
//! The `serve_http` / `RestService` adapters buffer request bodies up to
//! `DEFAULT_MAX_BODY_BYTES` (1 MiB) by default. They enforce the limit as
//! chunks arrive and preserve handler response headers. When you need an
//! HTTP-level check before transcoding (like a `415`), a custom over-limit
//! response body, or a cross-cutting response header, read the bytes under
//! your own policy and call the generated `transcode` with them.
//!
//! For a successful unary response, call `HttpResponse::into_http` before
//! adding your own headers. This preserves handler headers such as `ETag`
//! and `Location`. Build local error responses separately.
//!
//! The generated `transcode` takes the body as a complete `&[u8]` (it decodes the
//! whole thing as JSON), so this is about *what policy produces those bytes and
//! how you build the response* — not about streaming the body into the decoder.
//!
//! Run with:
//!
//! ```text
//! cargo run -p rest_over_grpc_examples --example custom_body_handling
//! ```

use bytes::Bytes;
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE};
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use rest_over_grpc::transcoding::{Transcode, TranscodeResponse};
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

/// A deliberately small cap so the example can show a `413` without a huge body.
const MAX_BODY: usize = 1024;

/// Marker for a body that exceeds [`MAX_BODY`].
struct TooLarge;

async fn handle(library: &Transcoder<InMemoryLibrary>, request: Request<Full<Bytes>>) -> Response<Vec<u8>> {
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

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let library = Transcoder::new(InMemoryLibrary);

    let requests = [
        ("read", Method::GET, "/v1/shelves/history", None, Vec::new()),
        (
            "create",
            Method::POST,
            "/v1/shelves",
            Some("application/json"),
            br#"{"theme":"mystery"}"#.to_vec(),
        ),
        (
            "wrong content type",
            Method::POST,
            "/v1/shelves",
            Some("text/plain"),
            b"not json".to_vec(),
        ),
        (
            "over cap",
            Method::POST,
            "/v1/shelves",
            Some("application/json"),
            vec![b'a'; MAX_BODY + 1],
        ),
    ];

    for (label, method, target, content_type, body) in requests {
        let mut builder = Request::builder().method(method.clone()).uri(target);
        if let Some(content_type) = content_type {
            builder = builder.header(CONTENT_TYPE, content_type);
        }
        let request = builder.body(Full::new(Bytes::from(body))).expect("request builds");

        let response = handle(&library, request).await;

        println!(
            "{label}: {method} {target} -> {} {}",
            response.status(),
            String::from_utf8_lossy(response.body())
        );
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;
    use http::header::{ETAG, LOCATION};

    use super::*;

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
}
