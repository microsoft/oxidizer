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
use http::header::CONTENT_TYPE;
use http::{Method, Request};
use http_body_util::Full;
use rest_over_grpc_examples::custom::{InMemoryLibrary, Transcoder};

mod custom_body;
use custom_body::{MAX_BODY, handle};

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
